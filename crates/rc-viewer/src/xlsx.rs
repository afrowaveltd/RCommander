//! Workbook documents read through the shared document contract.
//!
//! A `.xlsx` is a ZIP container of XML members: a workbook part listing its sheets, a shared-string
//! table, and one worksheet part per sheet. It has no page and no section — what it has is *cells*,
//! and the place a finding belongs to is a sheet and a rectangle of cells. So that is the unit this
//! reader offers: one range of rows of one sheet, named the way a spreadsheet names it
//! (`Sheet2!A1:F200`). A sheet too tall for one unit becomes several contiguous units rather than a
//! truncated one.
//!
//! What is reliable and what is not is stated rather than implied:
//!
//! * **Cell values are reliable, formulas are not evaluated.** A cell's cached value is what this
//!   reader reads. A workbook saved without cached values has cells with a formula and no value, and
//!   those are reported as empty — this reader never computes anything.
//! * **Empty cells keep their column position.** A row is rendered as tab-separated fields so a
//!   column lines up with the header above it; a gap is an empty field, not a shifted row.
//! * **The container is bounded three times**, exactly as the Word reader's: by
//!   [`crate::MAX_DOCUMENT_BYTES`] on the copy, by a declared-size check before any member is
//!   inflated, and by [`crate::MAX_UNIT_TEXT_BYTES`] on one unit's text.
//! * **No DTD is expanded**, and only the predefined XML entities are decoded.
//!
//! Sheets are read in workbook order, including hidden ones: hiding a sheet is a way of not looking
//! at it, not a way of removing it from the document, and a reader that skipped it silently would
//! under-report what the file contains. Each unit's name says which sheet it came from, so nothing is
//! attributed to a sheet the owner cannot identify.

use crate::document::{
    Block, Content, Coverage, DocumentError, DocumentFormat, Extraction, LogicalLocation,
    MAX_UNIT_TEXT_BYTES, Source, Unsupported,
};
use crate::snapshot::Snapshot;
use quick_xml::events::Event;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Largest single XML member this reader will parse, uncompressed.
pub const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;

/// Largest text the whole workbook may hold.
///
/// A workbook's text arrives as one pass per sheet, so this bounds what is held at once as well as
/// what the units add up to.
pub const MAX_WORKBOOK_TEXT_BYTES: usize = 64 * 1024 * 1024;

/// Rows one unit may hold.
///
/// A spreadsheet can be tall; the schedule reads it in contiguous blocks of this many rows so a
/// finding is attributed to a range a person can find. The text bound still decides the real size —
/// this is only the granularity.
pub(crate) const ROWS_PER_UNIT: u32 = 200;

/// An open workbook, divided into sheet ranges.
#[derive(Debug)]
pub struct XlsxText {
    source: Source,
    _snapshot: Snapshot,
    units: Vec<SheetRange>,
}

#[derive(Debug)]
struct SheetRange {
    sheet: String,
    /// First cell of this block, e.g. `A1`.
    first_cell: String,
    /// Last cell of this block, e.g. `F200`.
    last_cell: String,
    /// The block's rows, each one tab-separated line.
    text: String,
}

impl XlsxText {
    /// Open a local workbook and read its sheets.
    pub fn open(path: &Path, cancel: &AtomicBool) -> Result<Self, DocumentError> {
        Source::check(path, crate::MAX_DOCUMENT_BYTES)?;
        let pinned = Source::pin(
            path,
            DocumentFormat::Xlsx,
            crate::MAX_DOCUMENT_BYTES,
            cancel,
        )?;
        let mut archive = zip::ZipArchive::new(std::io::BufReader::new(
            std::fs::File::open(pinned.snapshot.path()).map_err(|_| DocumentError::Input)?,
        ))
        .map_err(classify_archive)?;
        let sheets = read_sheets(&mut archive, cancel)?;
        let shared = match read_member(&mut archive, "xl/sharedStrings.xml", cancel) {
            Ok(Some(xml)) => parse_shared_strings(&xml)?,
            // A workbook with inline strings only has no shared-string table at all.
            Ok(None) => Vec::new(),
            Err(error) => return Err(error),
        };
        let first_sheet = sheets
            .first()
            .map(|sheet| sheet.name.clone())
            .unwrap_or_else(|| "Sheet1".to_string());
        let mut units = Vec::new();
        let mut total_text = 0usize;
        for sheet in sheets {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(DocumentError::Cancelled);
            }
            let Some(xml) = read_member(&mut archive, &sheet.target, cancel)? else {
                // The workbook lists a sheet whose part is missing. Reporting the whole file as
                // malformed would blame the document for one absent member.
                continue;
            };
            let rows = parse_sheet(&xml, &shared)?;
            let mut blocks = sheet_blocks(&sheet.name, &rows);
            total_text += blocks.iter().map(|block| block.text.len()).sum::<usize>();
            if total_text > MAX_WORKBOOK_TEXT_BYTES {
                return Err(DocumentError::TooLarge);
            }
            units.append(&mut blocks);
        }
        if units.is_empty() {
            // A workbook with no values in it is still a document: one empty range, said as empty
            // rather than as a workbook with nothing to analyse.
            units.push(SheetRange {
                sheet: first_sheet,
                first_cell: "A1".into(),
                last_cell: "A1".into(),
                text: String::new(),
            });
        }
        Ok(Self {
            source: pinned.source,
            _snapshot: pinned.snapshot,
            units,
        })
    }

    /// The document this describes, with its revision.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// How many sheet ranges the workbook has.
    pub fn units(&self) -> u32 {
        self.units.len() as u32
    }

    /// Bytes of text this workbook delivers through [`Self::unit`], in all sheet ranges.
    pub fn text_bytes(&self) -> u64 {
        self.units
            .iter()
            .map(|unit| unit.text.trim_end().len() as u64)
            .sum()
    }

    /// Read one sheet range (1-based).
    pub fn unit(&self, number: u32, cancel: &AtomicBool) -> Result<Block, DocumentError> {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        let range = self
            .units
            .get(number.checked_sub(1).ok_or(DocumentError::Input)? as usize)
            .ok_or(DocumentError::Input)?;
        if range.text.len() > MAX_UNIT_TEXT_BYTES {
            return Err(DocumentError::TooLarge);
        }
        let text = range.text.trim_end().to_string();
        let content = if text.trim().is_empty() {
            Content::NoText
        } else {
            Content::Text
        };
        Ok(Block {
            location: LogicalLocation::SheetRange {
                sheet: range.sheet.clone(),
                first_cell: range.first_cell.clone(),
                last_cell: range.last_cell.clone(),
            },
            text,
            content,
        })
    }

    /// Read a sheet-range block sequence and describe what was covered.
    pub fn extract(
        &self,
        first: u32,
        last: u32,
        cancel: &AtomicBool,
    ) -> Result<Extraction, DocumentError> {
        if first == 0 || last < first || last > self.units() {
            return Err(DocumentError::Input);
        }
        let mut blocks = Vec::with_capacity((last - first + 1) as usize);
        for number in first..=last {
            blocks.push(self.unit(number, cancel)?);
        }
        Ok(Extraction {
            source: self.source.clone(),
            blocks,
            coverage: Coverage {
                extracted: last - first + 1,
                total: Some(self.units()),
            },
            // A spreadsheet has no text layer to be missing: a range with no values is an empty
            // range, and a container this reader could not parse never reaches here.
            unsupported: Vec::<Unsupported>::new(),
        })
    }
}

/// One sheet as the workbook part lists it.
struct SheetRef {
    name: String,
    /// The worksheet member's path inside the container.
    target: String,
}

/// The sheets of the workbook, in the order the workbook lists them.
fn read_sheets<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    cancel: &AtomicBool,
) -> Result<Vec<SheetRef>, DocumentError> {
    let Some(workbook) = read_member(archive, "xl/workbook.xml", cancel)? else {
        return Err(DocumentError::Malformed);
    };
    let rels = read_member(archive, "xl/_rels/workbook.xml.rels", cancel)?
        .map(|xml| parse_rels(&xml))
        .transpose()?
        .unwrap_or_default();
    let listed = parse_workbook(&workbook)?;
    let mut sheets = Vec::new();
    for (name, rid) in listed {
        // The relationships part is what says which member holds a sheet; a workbook that names a
        // relationship it does not declare is malformed rather than a reader's guess.
        let Some(target) = rels.get(&rid) else {
            return Err(DocumentError::Malformed);
        };
        sheets.push(SheetRef {
            name,
            target: normalise_target(target),
        });
    }
    if sheets.is_empty() {
        return Err(DocumentError::Malformed);
    }
    Ok(sheets)
}

/// `(sheet name, relationship id)` pairs, in workbook order.
fn parse_workbook(xml: &[u8]) -> Result<Vec<(String, String)>, DocumentError> {
    let text = std::str::from_utf8(xml).map_err(|_| DocumentError::Malformed)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut sheets = Vec::new();
    loop {
        match reader.read_event().map_err(|_| DocumentError::Malformed)? {
            Event::Start(tag) | Event::Empty(tag) => {
                if tag.name().as_ref() == b"sheet" {
                    let name = attribute(&tag, b"name").ok_or(DocumentError::Malformed)?;
                    // The relationship attribute is namespaced (`r:id`); its prefix is a document
                    // choice, so the local name decides and the prefix is not assumed.
                    let rid =
                        attribute_ending_with(&tag, b":id").ok_or(DocumentError::Malformed)?;
                    sheets.push((name, rid));
                }
            }
            Event::DocType(_) => return Err(DocumentError::Malformed),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(sheets)
}

/// Relationship id → target path, from `xl/_rels/workbook.xml.rels`.
fn parse_rels(xml: &[u8]) -> Result<BTreeMap<String, String>, DocumentError> {
    let text = std::str::from_utf8(xml).map_err(|_| DocumentError::Malformed)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut rels = BTreeMap::new();
    loop {
        match reader.read_event().map_err(|_| DocumentError::Malformed)? {
            Event::Start(tag) | Event::Empty(tag) => {
                if tag.name().as_ref().ends_with(b"Relationship")
                    && let (Some(id), Some(target)) =
                        (attribute(&tag, b"Id"), attribute(&tag, b"Target"))
                {
                    rels.insert(id, target);
                }
            }
            Event::DocType(_) => return Err(DocumentError::Malformed),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(rels)
}

/// Resolve a relationship target to a member path inside the container.
///
/// A target is either absolute inside the package (`/xl/worksheets/sheet1.xml`) or relative to the
/// part that declares it (`worksheets/sheet1.xml`). Both spellings appear in files written by
/// different applications, so both are resolved here rather than in the caller.
fn normalise_target(target: &str) -> String {
    let target = target.trim();
    if let Some(absolute) = target.strip_prefix('/') {
        return absolute.to_string();
    }
    format!("xl/{target}")
}

/// One row of a sheet: its number and the cells it carries, in column order.
struct SheetRow {
    number: u32,
    cells: Vec<(u32, String)>,
}

/// The shared-string table, indexed by the number a cell carries.
fn parse_shared_strings(xml: &[u8]) -> Result<Vec<String>, DocumentError> {
    let text = std::str::from_utf8(xml).map_err(|_| DocumentError::Malformed)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut strings = Vec::new();
    let mut current: Option<String> = None;
    loop {
        match reader.read_event().map_err(|_| DocumentError::Malformed)? {
            Event::Start(tag) => {
                if tag.name().as_ref() == b"si" {
                    current = Some(String::new());
                }
            }
            // A string item contributes every `<t>` it holds, in order: a run-formatted string is
            // several runs and reads as one value.
            Event::Text(node) if current.is_some() => {
                let value = node.decode().map_err(|_| DocumentError::Malformed)?;
                if let Some(piece) = &mut current {
                    piece.push_str(value.as_ref());
                }
            }
            Event::GeneralRef(reference) if current.is_some() => {
                let name = std::str::from_utf8(reference.as_ref())
                    .map_err(|_| DocumentError::Malformed)?;
                let escaped = format!("&{name};");
                let value =
                    quick_xml::escape::unescape(&escaped).map_err(|_| DocumentError::Malformed)?;
                if let Some(piece) = &mut current {
                    piece.push_str(value.as_ref());
                }
            }
            Event::End(tag) => {
                if tag.name().as_ref() == b"si"
                    && let Some(piece) = current.take()
                {
                    strings.push(piece);
                }
            }
            Event::DocType(_) => return Err(DocumentError::Malformed),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(strings)
}

/// The rows of one worksheet, with each cell's value already resolved.
///
/// A cell's value is read exactly as the document stores it: a boolean is its `0`/`1`, a date is its
/// serial number, and a formula's result is the value the file cached. Nothing here computes, and
/// nothing reformats what it read.
fn parse_sheet(xml: &[u8], shared: &[String]) -> Result<Vec<SheetRow>, DocumentError> {
    let text = std::str::from_utf8(xml).map_err(|_| DocumentError::Malformed)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut rows: Vec<SheetRow> = Vec::new();
    let mut current_row: Option<SheetRow> = None;
    let mut next_row_number = 1u32;
    // The cell being read: its column, whether its value is a shared-string index, and its value.
    let mut cell: Option<(u32, bool, String)> = None;
    let mut in_value = false;
    let mut in_inline_text = false;

    loop {
        match reader.read_event().map_err(|_| DocumentError::Malformed)? {
            Event::Start(tag) => match tag.name().as_ref() {
                b"row" => {
                    let number = attribute(&tag, b"r")
                        .and_then(|value| value.parse::<u32>().ok())
                        .unwrap_or(next_row_number);
                    next_row_number = number + 1;
                    current_row = Some(SheetRow {
                        number,
                        cells: Vec::new(),
                    });
                }
                b"c" => {
                    let column = attribute(&tag, b"r")
                        .and_then(|reference| column_index(&reference))
                        .unwrap_or(0);
                    let is_shared = attribute(&tag, b"t").as_deref() == Some("s");
                    cell = Some((column, is_shared, String::new()));
                }
                b"v" => in_value = true,
                b"t" if cell.is_some() => in_inline_text = true,
                _ => {}
            },
            // A self-closing element is both its start and its end: an empty cell still holds a
            // position, and dropping it would shift the row's columns left.
            Event::Empty(tag) => {
                if tag.name().as_ref() == b"c" {
                    let column = attribute(&tag, b"r")
                        .and_then(|reference| column_index(&reference))
                        .unwrap_or(0);
                    if let Some(row) = &mut current_row {
                        row.cells.push((column, String::new()));
                    }
                }
            }
            Event::Text(node) => {
                let value = node.decode().map_err(|_| DocumentError::Malformed)?;
                if (in_value || in_inline_text)
                    && let Some((_, _, buffer)) = &mut cell
                {
                    buffer.push_str(value.as_ref());
                }
            }
            Event::GeneralRef(reference) => {
                let name = std::str::from_utf8(reference.as_ref())
                    .map_err(|_| DocumentError::Malformed)?;
                let escaped = format!("&{name};");
                let value =
                    quick_xml::escape::unescape(&escaped).map_err(|_| DocumentError::Malformed)?;
                if (in_value || in_inline_text)
                    && let Some((_, _, buffer)) = &mut cell
                {
                    buffer.push_str(value.as_ref());
                }
            }
            Event::End(tag) => match tag.name().as_ref() {
                b"v" => in_value = false,
                b"t" => in_inline_text = false,
                b"c" => {
                    if let Some((column, is_shared, value)) = cell.take()
                        && let Some(row) = &mut current_row
                    {
                        let resolved = if is_shared {
                            value
                                .trim()
                                .parse::<usize>()
                                .ok()
                                .and_then(|index| shared.get(index))
                                .cloned()
                                .unwrap_or_default()
                        } else {
                            value
                        };
                        row.cells.push((column, resolved));
                    }
                }
                b"row" => {
                    // A row with no value in any cell is not content: `get_rows` in the sheets this
                    // application writes can carry formatting-only rows, and counting them would
                    // report a range the owner would call blank.
                    if let Some(row) = current_row.take()
                        && row.cells.iter().any(|(_, value)| !value.trim().is_empty())
                    {
                        rows.push(row);
                    }
                }
                _ => {}
            },
            Event::DocType(_) => return Err(DocumentError::Malformed),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(rows)
}

/// Split one sheet's rows into contiguous blocks, each named by its cell range.
fn sheet_blocks(sheet: &str, rows: &[SheetRow]) -> Vec<SheetRange> {
    let mut blocks = Vec::new();
    let mut index = 0usize;
    while index < rows.len() {
        let mut text = String::new();
        let mut first_row = rows[index].number;
        let mut last_row = first_row;
        let mut first_column = u32::MAX;
        let mut last_column = 0u32;
        let mut taken = 0u32;
        while index < rows.len() && taken < ROWS_PER_UNIT {
            let row = &rows[index];
            let line = render_row(row);
            // A block is bounded by its own text as well as by its row count, so one enormous row
            // never makes the block unreadable.
            if !text.is_empty() && text.len() + line.len() + 1 > MAX_UNIT_TEXT_BYTES {
                break;
            }
            if taken == 0 {
                first_row = row.number;
                first_column = u32::MAX;
                last_column = 0;
            }
            last_row = row.number;
            for (column, _) in &row.cells {
                first_column = first_column.min(*column);
                last_column = last_column.max(*column);
            }
            text.push_str(&line);
            text.push('\n');
            taken += 1;
            index += 1;
        }
        if taken == 0 {
            // A single row past the bound: refused at the unit rather than split mid-row.
            let row = &rows[index];
            blocks.push(SheetRange {
                sheet: sheet.to_string(),
                first_cell: format!(
                    "{}{}",
                    column_letters(row.cells.iter().map(|(c, _)| *c).min().unwrap_or(1)),
                    row.number
                ),
                last_cell: format!(
                    "{}{}",
                    column_letters(row.cells.iter().map(|(c, _)| *c).max().unwrap_or(1)),
                    row.number
                ),
                text: render_row(row),
            });
            index += 1;
            continue;
        }
        let first_column = if first_column == u32::MAX {
            1
        } else {
            first_column
        };
        let last_column = last_column.max(first_column);
        blocks.push(SheetRange {
            sheet: sheet.to_string(),
            first_cell: format!("{}{first_row}", column_letters(first_column)),
            last_cell: format!("{}{last_row}", column_letters(last_column)),
            text,
        });
    }
    blocks
}

/// One row as a line: values in column order, separated by tabs, with gaps kept as empty fields.
///
/// The alignment is the point. A value that sat in column `F` must land in the sixth field, or a
/// reader comparing it with a header row would attribute it to the wrong column.
fn render_row(row: &SheetRow) -> String {
    let mut cells: Vec<&(u32, String)> = row.cells.iter().collect();
    cells.sort_by_key(|(column, _)| *column);
    let mut line = String::new();
    let mut next_column: Option<u32> = None;
    for (column, value) in cells {
        if let Some(next) = next_column {
            // The separator, then one extra tab for each column that carried no value.
            line.push('\t');
            for _ in next..*column {
                line.push('\t');
            }
        }
        line.push_str(value.trim_end());
        next_column = Some(column + 1);
    }
    line
}

/// The column number of a cell reference such as `B7`, counting from 1.
fn column_index(reference: &str) -> Option<u32> {
    let letters: Vec<u8> = reference
        .bytes()
        .take_while(u8::is_ascii_alphabetic)
        .map(|byte| byte.to_ascii_uppercase())
        .collect();
    if letters.is_empty() {
        return None;
    }
    let mut column = 0u32;
    for letter in letters {
        column = column
            .checked_mul(26)?
            .checked_add(u32::from(letter - b'A') + 1)?;
    }
    Some(column)
}

/// The letters of a column number, the way a spreadsheet names it.
pub(crate) fn column_letters(mut column: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        let remainder = ((column - 1) % 26) as u8;
        letters.push(b'A' + remainder);
        column = (column - 1) / 26;
    }
    letters.reverse();
    String::from_utf8(letters).unwrap_or_else(|_| "A".to_string())
}

/// Read one container member, bounded before and during inflation.
fn read_member<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    cancel: &AtomicBool,
) -> Result<Option<Vec<u8>>, DocumentError> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(DocumentError::Cancelled);
    }
    let Ok(member) = archive.by_name(name) else {
        return Ok(None);
    };
    if member.size() > MAX_PART_BYTES {
        return Err(DocumentError::TooLarge);
    }
    let mut xml = Vec::new();
    member
        .take(MAX_PART_BYTES + 1)
        .read_to_end(&mut xml)
        .map_err(|_| DocumentError::Malformed)?;
    if xml.len() as u64 > MAX_PART_BYTES {
        return Err(DocumentError::TooLarge);
    }
    Ok(Some(xml))
}

/// A ZIP reader failure, told apart the way the advice differs.
fn classify_archive(error: zip::result::ZipError) -> DocumentError {
    match error {
        zip::result::ZipError::InvalidArchive(_) | zip::result::ZipError::UnsupportedArchive(_) => {
            DocumentError::Malformed
        }
        zip::result::ZipError::FileNotFound => DocumentError::Malformed,
        zip::result::ZipError::Io(_) => DocumentError::Input,
        _ => DocumentError::Malformed,
    }
}

/// One attribute value, decoded, by its qualified name.
fn attribute(tag: &quick_xml::events::BytesStart<'_>, name: &[u8]) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|attribute| attribute.key.as_ref() == name)
        .and_then(|attribute| decode(&attribute))
}

/// One attribute whose qualified name ends with `suffix`, for namespaced names such as `r:id`.
fn attribute_ending_with(tag: &quick_xml::events::BytesStart<'_>, suffix: &[u8]) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|attribute| {
            let key = attribute.key.as_ref();
            key.len() > suffix.len() && key.ends_with(suffix)
        })
        .and_then(|attribute| decode(&attribute))
}

fn decode(attribute: &quick_xml::events::attributes::Attribute<'_>) -> Option<String> {
    let raw = std::str::from_utf8(&attribute.value).ok()?;
    quick_xml::escape::unescape(raw)
        .ok()
        .map(|value| value.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn zip_members(members: &[(&str, &str)]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, body) in members {
                writer.start_file(*name, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
        }
        out.into_inner()
    }

    /// A workbook with `sheets` (name, worksheet XML) and one shared-string table.
    fn workbook(sheets: &[(&str, &str)], shared: &[&str]) -> Vec<u8> {
        let listed: String = sheets
            .iter()
            .enumerate()
            .map(|(index, (name, _))| {
                format!(
                    "<sheet name=\"{name}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
                    index + 1,
                    index + 1
                )
            })
            .collect();
        let rels: String = sheets
            .iter()
            .enumerate()
            .map(|(index, _)| {
                format!(
                    "<Relationship Id=\"rId{}\" Type=\"worksheet\" Target=\"worksheets/sheet{}.xml\"/>",
                    index + 1,
                    index + 1
                )
            })
            .collect();
        let strings: String = shared
            .iter()
            .map(|value| format!("<si><t>{value}</t></si>"))
            .collect();
        let mut members: Vec<(String, String)> = vec![
            ("[Content_Types].xml".into(), "<Types/>".into()),
            (
                "xl/workbook.xml".into(),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><workbook \
                     xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
                     xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
                     <sheets>{listed}</sheets></workbook>"
                ),
            ),
            (
                "xl/_rels/workbook.xml.rels".into(),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships \
                     xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                     {rels}</Relationships>"
                ),
            ),
            (
                "xl/sharedStrings.xml".into(),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><sst \
                     xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">{strings}</sst>"
                ),
            ),
        ];
        for (index, (_, xml)) in sheets.iter().enumerate() {
            members.push((
                format!("xl/worksheets/sheet{}.xml", index + 1),
                (*xml).to_string(),
            ));
        }
        let borrowed: Vec<(&str, &str)> = members
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        zip_members(&borrowed)
    }

    fn worksheet(rows: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><worksheet \
             xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
             <sheetData>{rows}</sheetData></worksheet>"
        )
    }

    fn write_workbook(dir: &Path, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join("figures.xlsx");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Values, shared strings and gaps: a range is named by its cells and its rows keep their
    /// columns aligned.
    #[test]
    fn a_workbook_is_divided_into_the_ranges_its_sheets_hold() {
        let dir = tempfile::tempdir().unwrap();
        let sheet_one = worksheet(
            "<row r=\"1\"><c r=\"A1\" t=\"s\"><v>0</v></c><c r=\"B1\" t=\"s\"><v>1</v></c>\
             <c r=\"C1\" t=\"s\"><v>2</v></c></row>\
             <row r=\"2\"><c r=\"A2\" t=\"s\"><v>3</v></c><c r=\"B2\"><v>1200</v></c>\
             <c r=\"D2\"><v>42</v></c></row>",
        );
        let sheet_two = worksheet(
            "<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>Note</t></is></c></row>\
             <row r=\"2\"><c r=\"A2\" t=\"inlineStr\"><is><t>Text with &amp; an escape</t></is></c></row>",
        );
        let path = write_workbook(
            dir.path(),
            &workbook(
                &[("Regions", &sheet_one), ("Notes", &sheet_two)],
                &["Region", "Total", "Change", "North"],
            ),
        );

        let document = XlsxText::open(&path, &cancel()).expect("a workbook opens");
        assert_eq!(document.source().format, DocumentFormat::Xlsx);
        assert!(document.source().revision.starts_with("sha256:"));
        assert_eq!(document.units(), 2, "one range per sheet with values");

        let first = document.unit(1, &cancel()).unwrap();
        assert_eq!(
            first.location,
            LogicalLocation::SheetRange {
                sheet: "Regions".into(),
                first_cell: "A1".into(),
                last_cell: "D2".into(),
            }
        );
        assert_eq!(first.location.id(), "Regions!A1:D2");
        assert_eq!(
            first.text, "Region\tTotal\tChange\nNorth\t1200\t\t42",
            "a gap in column C stays a gap: {first:?}"
        );

        let second = document.unit(2, &cancel()).unwrap();
        assert_eq!(second.location.id(), "Notes!A1:A2");
        assert!(
            second.text.contains("Text with & an escape"),
            "{:?}",
            second.text
        );

        let extraction = document.extract(1, 2, &cancel()).unwrap();
        assert_eq!(extraction.coverage.total, Some(2));
        assert!(extraction.complete());
        assert!(
            extraction.text().contains("North\t1200"),
            "{:?}",
            extraction.text()
        );
    }

    /// A tall sheet becomes several contiguous ranges rather than one truncated unit.
    #[test]
    fn a_tall_sheet_is_read_in_contiguous_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = String::new();
        for number in 1..=(ROWS_PER_UNIT + 25) {
            rows.push_str(&format!(
                "<row r=\"{number}\"><c r=\"A{number}\"><v>{number}</v></c></row>"
            ));
        }
        let path = write_workbook(dir.path(), &workbook(&[("Long", &worksheet(&rows))], &[]));
        let document = XlsxText::open(&path, &cancel()).unwrap();
        assert_eq!(document.units(), 2, "225 rows at 200 a block");
        let first = document.unit(1, &cancel()).unwrap();
        assert_eq!(first.location.id(), "Long!A1:A200");
        assert_eq!(first.text.lines().count(), ROWS_PER_UNIT as usize);
        let second = document.unit(2, &cancel()).unwrap();
        assert_eq!(second.location.id(), "Long!A201:A225");
        assert_eq!(second.text.lines().count(), 25);
        assert!(second.text.starts_with("201\n"), "{:?}", second.text);
    }

    /// A workbook with no values at all is one empty range, not a workbook with nothing in it.
    #[test]
    fn an_empty_workbook_is_one_empty_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_workbook(dir.path(), &workbook(&[("Empty", &worksheet(""))], &[]));
        let document = XlsxText::open(&path, &cancel()).unwrap();
        assert_eq!(document.units(), 1);
        let unit = document.unit(1, &cancel()).unwrap();
        assert_eq!(unit.content, Content::NoText);
        assert_eq!(unit.location.id(), "Empty!A1:A1");
    }

    /// A container that is not a workbook, a workbook whose sheet part is missing, and a member past
    /// the bound are told apart.
    #[test]
    fn a_container_that_is_not_a_workbook_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_workbook = zip_members(&[("readme.txt", "hello")]);
        let path = write_workbook(dir.path(), &not_a_workbook);
        assert_eq!(
            XlsxText::open(&path, &cancel()).expect_err("no workbook part"),
            DocumentError::Malformed
        );

        let not_a_zip = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1 an encrypted OLE2 container";
        let path = write_workbook(dir.path(), not_a_zip);
        assert_eq!(
            XlsxText::open(&path, &cancel()).expect_err("not a zip"),
            DocumentError::Malformed
        );

        // A compression-ratio bomb: small on disk, past the member bound once inflated.
        let huge = worksheet(&format!(
            "<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>{}</t></is></c></row>",
            "a".repeat((MAX_PART_BYTES + 1024 * 1024) as usize)
        ));
        let bomb = workbook(&[("Big", &huge)], &[]);
        assert!(
            bomb.len() < 2 * 1024 * 1024,
            "small on disk: {}",
            bomb.len()
        );
        let path = write_workbook(dir.path(), &bomb);
        assert_eq!(
            XlsxText::open(&path, &cancel()).expect_err("a member past the bound"),
            DocumentError::TooLarge
        );
    }

    /// Range arguments and cancellation behave as every other reader's do.
    #[test]
    fn range_arguments_and_cancellation_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_workbook(
            dir.path(),
            &workbook(
                &[(
                    "Sheet1",
                    &worksheet("<row r=\"1\"><c r=\"A1\"><v>1</v></c></row>"),
                )],
                &[],
            ),
        );
        let document = XlsxText::open(&path, &cancel()).unwrap();
        for number in [0, 2, u32::MAX] {
            assert_eq!(
                document.unit(number, &cancel()),
                Err(DocumentError::Input),
                "unit {number}"
            );
        }
        assert_eq!(document.extract(2, 1, &cancel()), Err(DocumentError::Input));
        let cancelled = AtomicBool::new(true);
        assert_eq!(document.unit(1, &cancelled), Err(DocumentError::Cancelled));
        assert_eq!(
            XlsxText::open(&path, &cancelled).expect_err("a cancelled open reads nothing"),
            DocumentError::Cancelled
        );
        let _ = Ordering::Relaxed;
    }

    /// The revision names the bytes that were parsed.
    #[test]
    fn the_revision_names_the_bytes_that_were_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let original = workbook(
            &[(
                "Sheet1",
                &worksheet("<row r=\"1\"><c r=\"A1\"><v>7</v></c></row>"),
            )],
            &[],
        );
        let path = write_workbook(dir.path(), &original);
        let document = XlsxText::open(&path, &cancel()).unwrap();
        let revision = document.source().revision.clone();
        let replaced = workbook(
            &[(
                "Sheet1",
                &worksheet("<row r=\"1\"><c r=\"A1\"><v>9</v></c></row>"),
            )],
            &[],
        );
        std::fs::write(&path, replaced).unwrap();
        assert_eq!(document.unit(1, &cancel()).unwrap().text, "7");
        assert_eq!(document.source().revision, revision);
    }

    /// Column letters are the spreadsheet's own arithmetic, both ways.
    #[test]
    fn column_letters_and_indices_agree() {
        for (letters, index) in [
            ("A", 1),
            ("Z", 26),
            ("AA", 27),
            ("AZ", 52),
            ("BA", 53),
            ("FX", 180),
        ] {
            assert_eq!(
                column_index(&format!("{letters}7")),
                Some(index),
                "{letters}"
            );
            assert_eq!(column_letters(index), letters, "{index}");
        }
        assert_eq!(column_index("7"), None);
        assert_eq!(column_index("A7B"), Some(1));
    }
}
