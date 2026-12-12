//! Reviewed release references for capabilities that need a separate application.
//!
//! These records describe manual options. They do not probe installed programs or attest to
//! readiness, and contain no executable command or tool binding.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityGoal {
    PdfOcr,
}

impl CapabilityGoal {
    pub const PDF_OCR_KEY: &str = "pdf.ocr";

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            Self::PDF_OCR_KEY => Some(Self::PdfOcr),
            _ => None,
        }
    }

    pub fn offer(self) -> Option<AcquisitionOffer> {
        self.offer_for(std::env::consts::OS, std::env::consts::ARCH)
    }

    fn offer_for(self, os: &str, arch: &str) -> Option<AcquisitionOffer> {
        match self {
            Self::PdfOcr => pdfcraft(os, arch),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AcquisitionOffer {
    pub name: &'static str,
    pub author: &'static str,
    pub license: &'static str,
    pub version: &'static str,
    pub project_url: &'static str,
    pub release_url: &'static str,
    pub asset: &'static str,
    pub download_bytes: u64,
}

fn pdfcraft(os: &str, arch: &str) -> Option<AcquisitionOffer> {
    // The pinned README documents the built-in desktop OCR. The release API publishes these
    // package names and byte counts. See the TR.3 entry in ImplementationStatus.md.
    let (asset, download_bytes) = match (os, arch) {
        ("linux", "x86_64") => ("pdfcraft-0.23.2-linux-x86_64.AppImage", 151_304_696),
        ("windows", "x86_64") => ("pdfcraft-0.23.2-windows-x64-portable.zip", 165_738_879),
        _ => return None,
    };
    Some(AcquisitionOffer {
        name: "PdfCraft",
        author: "ArtCraft Team",
        license: "MIT OR Apache-2.0",
        version: "0.23.2",
        project_url: "https://github.com/storytold/pdfcraft",
        release_url: "https://github.com/storytold/pdfcraft/releases/tag/v0.23.2",
        asset,
        download_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_packages_match_the_exact_target() {
        let goal = CapabilityGoal::PdfOcr;
        let linux = goal.offer_for("linux", "x86_64").unwrap();
        let windows = goal.offer_for("windows", "x86_64").unwrap();
        assert!(linux.asset.ends_with(".AppImage"));
        assert!(windows.asset.ends_with("-portable.zip"));
        assert_eq!(linux.download_bytes, 151_304_696);
        assert_eq!(windows.download_bytes, 165_738_879);
        assert_eq!(linux.release_url, windows.release_url);
        assert!(goal.offer_for("linux", "aarch64").is_none());
        assert!(goal.offer_for("macos", "x86_64").is_none());
    }
}
