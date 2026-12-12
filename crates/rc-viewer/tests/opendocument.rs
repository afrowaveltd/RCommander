use rc_viewer::{Content, Document, DocumentError, DocumentFormat, LocationUnit, LogicalLocation};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const NS: &str = r#"xmlns:o="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
xmlns:t="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
xmlns:s="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
xmlns:d="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
xmlns:p="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0"
xmlns:x="urn:unrelated""#;

fn body(kind: &str, content: &str) -> String {
    format!(
        "<o:document-content {NS}><o:body><o:{kind}>{content}</o:{kind}></o:body></o:document-content>"
    )
}

fn fixture(
    format: DocumentFormat,
    content: &str,
    manifest: Option<&str>,
) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("document.{}", format.suffix()));
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    let media = match format {
        DocumentFormat::Odt => "text",
        DocumentFormat::Ods => "spreadsheet",
        DocumentFormat::Odp => "presentation",
        _ => unreachable!(),
    };
    zip.start_file("mimetype", options).unwrap();
    write!(zip, "application/vnd.oasis.opendocument.{media}").unwrap();
    zip.start_file("content.xml", options).unwrap();
    zip.write_all(content.as_bytes()).unwrap();
    if let Some(manifest) = manifest {
        zip.start_file("META-INF/manifest.xml", options).unwrap();
        zip.write_all(manifest.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    (dir, path)
}

#[test]
fn odt_sections_preserve_headings_and_text_from_arbitrary_namespace_prefixes() {
    let xml = body(
        "text",
        r#"
        <t:p>Before the first heading</t:p>
        <t:h t:outline-level="1">Results &amp; outlook</t:h>
        <t:p>First<t:s t:c="2"/><t:span>quarter</t:span><t:tab/>42<t:line-break/>Next line
        <o:annotation><t:p>PRIVATE COMMENT</t:p></o:annotation></t:p>
        <x:h>NOT A HEADING</x:h>
        <t:tracked-changes><t:p>OLD TEXT</t:p></t:tracked-changes>
        <t:section t:name="Appendix"><t:h t:outline-level="2">Appendix</t:h></t:section>
    "#,
    );
    let (_dir, path) = fixture(DocumentFormat::Odt, &xml, None);
    let cancel = AtomicBool::new(false);
    assert!(Document::readable(DocumentFormat::Odt));
    let doc = Document::open(&path, DocumentFormat::Odt, &cancel).unwrap();
    assert_eq!(doc.unit(), LocationUnit::Section);
    let extract = doc.extract(2, 3, &cancel).unwrap();
    assert_eq!(
        (extract.coverage.extracted, extract.coverage.total),
        (2, Some(3))
    );
    assert_eq!(
        extract.blocks[0].location,
        LogicalLocation::Section {
            number: 2,
            sections: 3,
            heading: Some("Results & outlook".into()),
        }
    );
    assert_eq!(
        extract.blocks[0].text,
        "Results & outlook\nFirst  quarter\t42\nNext line"
    );
    assert_eq!(extract.blocks[1].text, "Appendix");
    assert!(!extract.needs_ocr());
}

#[test]
fn ods_repeats_keep_rows_columns_and_values_at_their_actual_addresses() {
    let xml = body(
        "spreadsheet",
        r#"
        <s:table s:name="West &amp; North">
          <s:table-header-rows><s:table-row s:number-rows-repeated="2">
            <s:table-cell s:number-columns-repeated="2"/>
            <s:table-cell o:value-type="float" o:value="12.345" s:formula="of:=A1"><t:p>12.35</t:p></s:table-cell>
            <s:covered-table-cell/>
            <s:table-cell s:number-columns-repeated="2"><t:p>West</t:p></s:table-cell>
          </s:table-row></s:table-header-rows>
          <s:table-row s:number-rows-repeated="50000"><s:table-cell s:number-columns-repeated="1000000"/></s:table-row>
          <s:table-row><s:table-cell o:value-type="boolean" o:boolean-value="true"/></s:table-row>
        </s:table>
        <s:table s:name="Empty"><s:table-row/></s:table>
    "#,
    );
    let (_dir, path) = fixture(DocumentFormat::Ods, &xml, None);
    let cancel = AtomicBool::new(false);
    assert!(Document::readable(DocumentFormat::Ods));
    let doc = Document::open(&path, DocumentFormat::Ods, &cancel).unwrap();
    assert_eq!(doc.unit(), LocationUnit::SheetRange);
    let extract = doc.extract(1, 3, &cancel).unwrap();
    assert!(extract.complete());
    assert_eq!(extract.blocks[0].location.id(), "West & North!A1:F2");
    let row = "\t\t12.345 [formula: of:=A1]\t\tWest\tWest";
    assert_eq!(extract.blocks[0].text, format!("{row}\n{row}"));
    assert_eq!(
        extract.blocks[1].location.id(),
        "West & North!A50003:A50003"
    );
    assert_eq!(extract.blocks[1].text, "true");
    assert_eq!(extract.blocks[2].location.id(), "Empty!A1:A1");
    assert_eq!(extract.blocks[2].content, Content::NoText);
}

#[test]
fn odp_keeps_slide_order_and_counts_image_only_slides() {
    let xml = body(
        "presentation",
        r#"
        <d:page d:name="Z"><d:frame><d:text-box><t:p>Title</t:p><t:p>Slide text</t:p></d:text-box></d:frame>
        <p:notes><t:p>Speaker notes are separate</t:p></p:notes></d:page>
        <d:page d:name="A"><d:frame><d:image/></d:frame></d:page>
    "#,
    );
    let (_dir, path) = fixture(DocumentFormat::Odp, &xml, None);
    let cancel = AtomicBool::new(false);
    assert!(Document::readable(DocumentFormat::Odp));
    let doc = Document::open(&path, DocumentFormat::Odp, &cancel).unwrap();
    assert_eq!(doc.unit(), LocationUnit::Slide);
    let extract = doc.extract(1, 2, &cancel).unwrap();
    assert_eq!(
        extract.blocks[0].location,
        LogicalLocation::Slide {
            number: 1,
            slides: 2
        }
    );
    assert_eq!(extract.blocks[0].text, "Title\nSlide text");
    assert_eq!(extract.blocks[1].content, Content::NoText);
    assert!(extract.complete());
    assert!(!extract.needs_ocr());
}

#[test]
fn distinguishes_encryption_bad_structure_and_excessive_expansion() {
    let manifest = r#"<m:manifest xmlns:m="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">
        <m:file-entry m:full-path="content.xml"><m:encryption-data/></m:file-entry></m:manifest>"#;
    let odt = DocumentFormat::Odt;
    let ods = DocumentFormat::Ods;
    let cancel = AtomicBool::new(false);
    let cases = [
        (
            odt,
            "ciphertext".into(),
            Some(manifest),
            DocumentError::Encrypted,
        ),
        (odt, body("spreadsheet", ""), None, DocumentError::Malformed),
        (
            odt,
            body("text", "<t:p>unclosed"),
            None,
            DocumentError::Malformed,
        ),
        (
            odt,
            body("text", "<t:p>&unknown;</t:p>"),
            None,
            DocumentError::Malformed,
        ),
        (
            odt,
            format!(
                "<!DOCTYPE o:document-content [<!ENTITY x SYSTEM 'file:///secret'>]>{}",
                body("text", "")
            ),
            None,
            DocumentError::Malformed,
        ),
        (
            odt,
            body("text", "<t:p><t:s t:c=\"2000000\"/></t:p>"),
            None,
            DocumentError::TooLarge,
        ),
        (
            ods,
            body(
                "spreadsheet",
                "<s:table s:name=\"Table\"><s:table-row s:number-rows-repeated=\"4000000000\"><s:table-cell><t:p>X</t:p></s:table-cell></s:table-row></s:table>",
            ),
            None,
            DocumentError::TooLarge,
        ),
    ];
    for (format, xml, manifest, expected) in cases {
        let (_dir, path) = fixture(format, &xml, manifest);
        assert_eq!(
            Document::open(&path, format, &cancel).unwrap_err(),
            expected
        );
    }
}

#[test]
fn cancellation_and_revision_describe_the_bytes_that_were_read() {
    let format = DocumentFormat::Odt;
    let (_dir, path) = fixture(format, &body("text", "<t:p>Initial</t:p>"), None);
    let cancel = AtomicBool::new(true);
    assert_eq!(
        Document::open(&path, format, &cancel).unwrap_err(),
        DocumentError::Cancelled
    );
    cancel.store(false, Ordering::Relaxed);
    let doc = Document::open(&path, format, &cancel).unwrap();
    let (_replacement, revised) = fixture(format, &body("text", "<t:p>Revised</t:p>"), None);
    std::fs::copy(revised, &path).unwrap();
    let new_doc = Document::open(&path, format, &cancel).unwrap();
    assert_ne!(doc.source().revision, new_doc.source().revision);
    assert_eq!(doc.unit_at(1, &cancel).unwrap().text, "Initial");
    assert_eq!(new_doc.unit_at(1, &cancel).unwrap().text, "Revised");
    assert_eq!(doc.unit_at(0, &cancel), Err(DocumentError::Input));
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(doc.unit_at(1, &cancel), Err(DocumentError::Cancelled));
}
