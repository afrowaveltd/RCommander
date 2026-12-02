//! Viewer-specific options for the shared text encoding implementation.

use crate::options::EncodingChoice;
pub use rc_core::text_encoding::decode_text;
pub(crate) use rc_core::text_encoding::{
    BOM_UTF8, Scent, decode_with, looks_like_text, sniff_name,
};

pub(crate) fn resolve(bytes: &[u8], choice: &EncodingChoice) -> Scent {
    match choice {
        EncodingChoice::Auto => rc_core::text_encoding::resolve_label(bytes, ""),
        EncodingChoice::Explicit(label) => rc_core::text_encoding::resolve_label(bytes, label),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_honours_encoding_choice() {
        let bytes = [0xE8, b'a'];
        let auto = resolve(&bytes, &EncodingChoice::Auto);
        let explicit = resolve(&bytes, &EncodingChoice::Explicit("windows-1250"));
        assert_eq!(explicit.name, "windows-1250");
        assert_ne!(auto.name, "windows-1250");
    }
}
