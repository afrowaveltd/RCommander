//! Spreadsheet rows use run-length encoding for both cells and rows.

use super::xml::{OFFICE, TABLE, Xml, append, check_length};
use super::{Budget, block};
use crate::xlsx::{ROWS_PER_UNIT, column_letters};
use crate::{Block, DocumentError, LogicalLocation, MAX_UNIT_TEXT_BYTES};

pub(super) fn read(xml: &mut Xml<'_, '_>) -> Result<Vec<Block>, DocumentError> {
    let mut blocks = Vec::new();
    let mut budget = Budget::default();
    while let Some(tag) = xml.child()? {
        if xml.name(&tag)? != (TABLE, b"table") {
            xml.skip()?;
            continue;
        }
        let name = xml
            .attr(&tag, TABLE, b"name")?
            .ok_or(DocumentError::Malformed)?;
        check_length(0, name.len())?;
        let mut sheet = Sheet {
            name: &name,
            row: 0,
            range: Range::default(),
            blocks: &mut blocks,
            budget: &mut budget,
            started: false,
        };
        sheet.read_rows(xml)?;
        if !sheet.started {
            sheet.range.first_row = 1;
            sheet.range.last_row = 1;
        }
        sheet.flush()?;
    }
    if blocks.is_empty() {
        return Err(DocumentError::Malformed);
    }
    Ok(blocks)
}

struct Sheet<'a> {
    name: &'a str,
    row: u32,
    range: Range,
    blocks: &'a mut Vec<Block>,
    budget: &'a mut Budget,
    started: bool,
}

#[derive(Default)]
struct Range {
    first_row: u32,
    last_row: u32,
    last_column: u32,
    text: String,
}

impl Sheet<'_> {
    fn read_rows(&mut self, xml: &mut Xml<'_, '_>) -> Result<(), DocumentError> {
        while let Some(tag) = xml.child()? {
            match xml.name(&tag)? {
                (TABLE, b"table-row") => {
                    let repeats = xml.repeat(&tag, TABLE, b"number-rows-repeated")?;
                    let (line, last_column) = read_row(xml)?;
                    let end = self
                        .row
                        .checked_add(repeats)
                        .ok_or(DocumentError::TooLarge)?;
                    if !line.is_empty() {
                        self.add_rows(xml, &line, last_column, end)?;
                    }
                    self.row = end;
                }
                (TABLE, b"table-header-rows" | b"table-rows" | b"table-row-group") => {
                    self.read_rows(xml)?
                }
                _ => xml.skip()?,
            }
        }
        Ok(())
    }

    fn add_rows(
        &mut self,
        xml: &Xml<'_, '_>,
        line: &str,
        last_column: u32,
        end: u32,
    ) -> Result<(), DocumentError> {
        let repeats = (end - self.row) as usize;
        if repeats.saturating_mul(line.len().max(1)) > super::MAX_TEXT_BYTES
            || repeats.div_ceil(ROWS_PER_UNIT as usize) > super::MAX_UNITS
        {
            return Err(DocumentError::TooLarge);
        }
        for row in self.row + 1..=end {
            if self.range.first_row != 0 {
                let separators = (row - self.range.last_row) as usize;
                if row - self.range.first_row >= ROWS_PER_UNIT
                    || self.range.text.len() + separators + line.len() > MAX_UNIT_TEXT_BYTES
                {
                    xml.check()?;
                    self.flush()?;
                } else {
                    self.range
                        .text
                        .extend(std::iter::repeat_n('\n', separators));
                }
            }
            if self.range.first_row == 0 {
                self.range.first_row = row;
            }
            self.range.last_row = row;
            self.range.last_column = self.range.last_column.max(last_column);
            append(&mut self.range.text, line)?;
        }
        self.started = true;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DocumentError> {
        let range = std::mem::take(&mut self.range);
        if range.first_row == 0 {
            return Ok(());
        }
        // Count the label as retained text too: one long sheet name can appear in many ranges.
        self.budget.record(&range.text, self.name.len())?;
        let column = column_letters(range.last_column.max(1));
        self.blocks.push(block(
            LogicalLocation::SheetRange {
                sheet: self.name.to_string(),
                first_cell: format!("A{}", range.first_row),
                last_cell: format!("{column}{}", range.last_row),
            },
            range.text,
        ));
        Ok(())
    }
}

fn read_row(xml: &mut Xml<'_, '_>) -> Result<(String, u32), DocumentError> {
    let mut line = String::new();
    let mut column = 0u32;
    let mut last_value = 0u32;
    while let Some(tag) = xml.child()? {
        let name = xml.name(&tag)?;
        if !matches!(name, (TABLE, b"table-cell" | b"covered-table-cell")) {
            xml.skip()?;
            continue;
        }
        let repeats = xml.repeat(&tag, TABLE, b"number-columns-repeated")?;
        let text = if name.1 == b"table-cell" {
            let cached = match xml.attr(&tag, OFFICE, b"value-type")?.as_deref() {
                Some("float" | "percentage" | "currency") => xml.attr(&tag, OFFICE, b"value")?,
                Some("boolean") => xml.attr(&tag, OFFICE, b"boolean-value")?,
                Some("date") => xml.attr(&tag, OFFICE, b"date-value")?,
                Some("time") => xml.attr(&tag, OFFICE, b"time-value")?,
                Some("string") => xml.attr(&tag, OFFICE, b"string-value")?,
                _ => None,
            };
            let formula = xml.attr(&tag, TABLE, b"formula")?;
            let display = super::read_paragraphs(xml)?;
            let value = cached.as_deref().unwrap_or(&display);
            let mut text = value.replace(['\n', '\r'], "\\n").replace('\t', "\\t");
            if let Some(formula) = formula {
                if !text.is_empty() {
                    append(&mut text, " ")?;
                }
                append(&mut text, "[formula: ")?;
                append(
                    &mut text,
                    &formula.replace(['\n', '\r'], "\\n").replace('\t', "\\t"),
                )?;
                append(&mut text, "]")?;
            }
            text
        } else {
            xml.skip()?;
            String::new()
        };

        let end = column.checked_add(repeats).ok_or(DocumentError::TooLarge)?;
        if !text.is_empty() {
            let first = column + 1;
            let separator_count = (if last_value == 0 {
                first - 1
            } else {
                first - last_value
            }) as usize;
            let extra = (text.len() + 1)
                .saturating_mul(repeats as usize)
                .saturating_sub(1);
            check_length(line.len(), separator_count.saturating_add(extra))?;
            line.extend(std::iter::repeat_n('\t', separator_count));
            line.push_str(&text);
            for _ in 1..repeats {
                line.push('\t');
                line.push_str(&text);
            }
            last_value = end;
        }
        column = end;
    }
    Ok((line, last_value))
}
