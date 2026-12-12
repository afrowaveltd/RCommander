use crate::{DocumentError, MAX_UNIT_TEXT_BYTES};
use quick_xml::NsReader;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::name::{QName, ResolveResult};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(super) const OFFICE: &[u8] = b"urn:oasis:names:tc:opendocument:xmlns:office:1.0";
pub(super) const TEXT: &[u8] = b"urn:oasis:names:tc:opendocument:xmlns:text:1.0";
pub(super) const TABLE: &[u8] = b"urn:oasis:names:tc:opendocument:xmlns:table:1.0";
pub(super) const DRAW: &[u8] = b"urn:oasis:names:tc:opendocument:xmlns:drawing:1.0";
pub(super) const MANIFEST: &[u8] = b"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0";

/// A bounded cursor over one ODF XML part. The caller consumes each element from its opening tag.
pub(super) struct Xml<'data, 'work> {
    reader: NsReader<&'data [u8]>,
    work: &'work Work<'work>,
    depth: usize,
    events: usize,
}

pub(super) struct Work<'a> {
    pub cancel: &'a AtomicBool,
    pub deadline: Instant,
}

impl Work<'_> {
    pub fn check(&self) -> Result<(), DocumentError> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(DocumentError::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(DocumentError::Timeout);
        }
        Ok(())
    }
}

impl<'data, 'work> Xml<'data, 'work> {
    pub fn new(data: &'data [u8], work: &'work Work<'work>) -> Result<Self, DocumentError> {
        let data = std::str::from_utf8(data).map_err(|_| DocumentError::Malformed)?;
        let mut reader = NsReader::from_str(data);
        reader.config_mut().expand_empty_elements = true;
        Ok(Self {
            reader,
            work,
            depth: 0,
            events: 0,
        })
    }

    pub fn check(&self) -> Result<(), DocumentError> {
        self.work.check()
    }

    fn next(&mut self) -> Result<Event<'data>, DocumentError> {
        self.check()?;
        self.events += 1;
        if self.events > 2_000_000 {
            return Err(DocumentError::TooLarge);
        }
        let event = self
            .reader
            .read_event()
            .map_err(|_| DocumentError::Malformed)?;
        match &event {
            Event::Start(tag) => {
                self.depth += 1;
                if self.depth > 128 {
                    return Err(DocumentError::TooLarge);
                }
                self.resolve(tag.name(), false)?;
            }
            Event::End(_) => {
                self.depth = self.depth.checked_sub(1).ok_or(DocumentError::Malformed)?
            }
            Event::DocType(_) => return Err(DocumentError::Malformed),
            Event::GeneralRef(reference) => {
                decode_reference(reference)?;
            }
            Event::Eof if self.depth > 0 => return Err(DocumentError::Malformed),
            _ => {}
        }
        Ok(event)
    }

    fn resolve<'name>(
        &self,
        name: QName<'name>,
        attribute: bool,
    ) -> Result<(&[u8], &'name [u8]), DocumentError> {
        let (namespace, local) = self.reader.resolver().resolve(name, !attribute);
        let namespace = match namespace {
            ResolveResult::Bound(namespace) => namespace.into_inner(),
            ResolveResult::Unbound => &[],
            ResolveResult::Unknown(_) => return Err(DocumentError::Malformed),
        };
        Ok((namespace, local.into_inner()))
    }

    pub fn name<'name>(
        &self,
        tag: &'name BytesStart<'_>,
    ) -> Result<(&[u8], &'name [u8]), DocumentError> {
        self.resolve(tag.name(), false)
    }

    pub fn attr<'tag>(
        &self,
        tag: &'tag BytesStart<'_>,
        namespace: &[u8],
        local: &[u8],
    ) -> Result<Option<Cow<'tag, str>>, DocumentError> {
        for attribute in tag.attributes() {
            let attribute = attribute.map_err(|_| DocumentError::Malformed)?;
            if self.resolve(attribute.key, true)? == (namespace, local) {
                check_length(0, attribute.value.len())?;
                return attribute
                    .decoded_and_normalized_value(
                        quick_xml::XmlVersion::Implicit1_0,
                        self.reader.decoder(),
                    )
                    .map(Some)
                    .map_err(|_| DocumentError::Malformed);
            }
        }
        Ok(None)
    }

    pub fn repeat(
        &self,
        tag: &BytesStart<'_>,
        namespace: &[u8],
        local: &[u8],
    ) -> Result<u32, DocumentError> {
        let Some(value) = self.attr(tag, namespace, local)? else {
            return Ok(1);
        };
        let count = value
            .trim()
            .parse::<u32>()
            .map_err(|_| DocumentError::Malformed)?;
        if count == 0 {
            return Err(DocumentError::Malformed);
        }
        Ok(count)
    }

    /// Find a document's root element, allowing the XML prologue and comments.
    pub fn root(&mut self, namespace: &[u8], local: &[u8]) -> Result<(), DocumentError> {
        match self.child()? {
            Some(tag) if self.name(&tag)? == (namespace, local) => Ok(()),
            _ => Err(DocumentError::Malformed),
        }
    }

    /// Get the next child after the previous one was consumed, or the end of the parent.
    pub fn child(&mut self) -> Result<Option<BytesStart<'data>>, DocumentError> {
        loop {
            match self.next()? {
                Event::Start(tag) => return Ok(Some(tag)),
                Event::End(_) | Event::Eof => return Ok(None),
                Event::Text(text) if text.iter().all(u8::is_ascii_whitespace) => {}
                Event::Comment(_) | Event::Decl(_) | Event::PI(_) => {}
                _ => return Err(DocumentError::Malformed),
            }
        }
    }

    pub fn skip(&mut self) -> Result<(), DocumentError> {
        let depth = self.depth;
        while self.depth >= depth {
            self.next()?;
        }
        Ok(())
    }

    pub fn paragraph(&mut self) -> Result<String, DocumentError> {
        let depth = self.depth;
        let mut text = String::new();
        let mut pending_space = false;
        while self.depth >= depth {
            match self.next()? {
                Event::Start(tag) => match self.name(&tag)? {
                    (TEXT, b"s") => {
                        flush_space(&mut text, &mut pending_space)?;
                        let count = self.repeat(&tag, TEXT, b"c")? as usize;
                        check_length(text.len(), count)?;
                        text.extend(std::iter::repeat_n(' ', count));
                        self.skip()?;
                    }
                    (TEXT, b"tab" | b"line-break") => {
                        pending_space = false;
                        let character = if self.name(&tag)?.1 == b"tab" {
                            "\t"
                        } else {
                            "\n"
                        };
                        append(&mut text, character)?;
                        self.skip()?;
                    }
                    (
                        TEXT,
                        b"span" | b"a" | b"meta" | b"meta-field" | b"sequence" | b"page-number",
                    ) => {}
                    _ => self.skip()?,
                },
                Event::Text(value) => {
                    let value = value
                        .xml10_content()
                        .map_err(|_| DocumentError::Malformed)?;
                    append_collapsed(&mut text, &mut pending_space, &value)?;
                }
                Event::CData(value) => {
                    let value = value
                        .xml10_content()
                        .map_err(|_| DocumentError::Malformed)?;
                    append_collapsed(&mut text, &mut pending_space, &value)?;
                }
                Event::GeneralRef(reference) => {
                    append_collapsed(
                        &mut text,
                        &mut pending_space,
                        decode_reference(&reference)?.encode_utf8(&mut [0; 4]),
                    )?;
                }
                _ => {}
            }
        }
        Ok(text)
    }
}

pub(super) fn check_length(current: usize, extra: usize) -> Result<(), DocumentError> {
    if extra > MAX_UNIT_TEXT_BYTES.saturating_sub(current) {
        return Err(DocumentError::TooLarge);
    }
    Ok(())
}

pub(super) fn append(text: &mut String, value: &str) -> Result<(), DocumentError> {
    check_length(text.len(), value.len())?;
    text.push_str(value);
    Ok(())
}

pub(super) fn append_line(text: &mut String, value: &str) -> Result<(), DocumentError> {
    if !text.is_empty() {
        append(text, "\n")?;
    }
    append(text, value)
}

fn flush_space(text: &mut String, pending_space: &mut bool) -> Result<(), DocumentError> {
    if std::mem::take(pending_space) && !text.is_empty() {
        append(text, " ")?;
    }
    Ok(())
}

fn append_collapsed(
    text: &mut String,
    pending_space: &mut bool,
    value: &str,
) -> Result<(), DocumentError> {
    for chunk in value.split_inclusive([' ', '\t', '\r', '\n']) {
        let word = chunk.trim_end_matches([' ', '\t', '\r', '\n']);
        if !word.is_empty() {
            flush_space(text, pending_space)?;
            append(text, word)?;
        }
        *pending_space |= word.len() != chunk.len();
    }
    Ok(())
}

fn decode_reference(reference: &BytesRef<'_>) -> Result<char, DocumentError> {
    match &reference[..] {
        b"amp" => Ok('&'),
        b"lt" => Ok('<'),
        b"gt" => Ok('>'),
        b"apos" => Ok('\''),
        b"quot" => Ok('"'),
        _ => reference
            .resolve_char_ref()
            .map_err(|_| DocumentError::Malformed)?
            .ok_or(DocumentError::Malformed),
    }
}
