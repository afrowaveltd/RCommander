//! Reviewed release references for capabilities that need a separate application.
//!
//! These records describe manual options. They do not probe installed programs or attest to
//! readiness, and contain no executable command or tool binding.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityGoal {
    PdfOcr,
    ImageEdit,
}

impl CapabilityGoal {
    pub const PDF_OCR_KEY: &str = "pdf.ocr";
    pub const IMAGE_EDIT_KEY: &str = "image.edit";

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            Self::PDF_OCR_KEY => Some(Self::PdfOcr),
            Self::IMAGE_EDIT_KEY => Some(Self::ImageEdit),
            _ => None,
        }
    }

    pub fn offer(self) -> Option<AcquisitionOffer> {
        self.offer_for(std::env::consts::OS, std::env::consts::ARCH)
    }

    fn offer_for(self, os: &str, arch: &str) -> Option<AcquisitionOffer> {
        match self {
            Self::PdfOcr => craft_app("pdfcraft")?.offer_for(os, arch),
            Self::ImageEdit => craft_app("photocraft")?.offer_for(os, arch),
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

pub const CRAFT_LAUNCHER_URL: &str = "https://github.com/storytold/craft-launcher#downloads";
pub const CRAFT_AUTHOR: &str = "ArtCraft Team";

/// A reviewed entry in the local catalogue of optional Craft applications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CraftApp {
    pub id: &'static str,
    pub name: &'static str,
    pub project_url: &'static str,
    version: &'static str,
    release_url: &'static str,
    linux: (&'static str, u64),
    windows: (&'static str, u64),
}

macro_rules! craft_app {
    ($id:literal, $name:literal, $version:literal, $linux:literal, $windows:literal) => {
        CraftApp {
            id: $id,
            name: $name,
            project_url: concat!("https://github.com/storytold/", $id),
            version: $version,
            release_url: concat!(
                "https://github.com/storytold/",
                $id,
                "/releases/tag/v",
                $version
            ),
            linux: (
                concat!($id, "-", $version, "-linux-x86_64.AppImage"),
                $linux,
            ),
            windows: (
                concat!($id, "-", $version, "-windows-x64-portable.zip"),
                $windows,
            ),
        }
    };
}

// Exact asset names, sizes and licences from the official release API and tagged workspaces.
const CRAFT_APPS: &[CraftApp] = &[
    craft_app!("pdfcraft", "PdfCraft", "0.23.2", 151_304_696, 165_738_879),
    craft_app!("gridcraft", "GridCraft", "0.20.0", 60_115_448, 63_113_797),
    craft_app!("wordcraft", "WordCraft", "0.21.0", 161_446_392, 174_731_870),
    craft_app!("deckcraft", "DeckCraft", "0.20.0", 104_925_688, 111_137_479),
    craft_app!(
        "photocraft",
        "PhotoCraft",
        "0.24.6",
        194_345_464,
        216_408_913
    ),
];

pub fn craft_app(id: &str) -> Option<CraftApp> {
    CRAFT_APPS.iter().find(|app| app.id == id).copied()
}

impl CraftApp {
    pub fn offer(self) -> Option<AcquisitionOffer> {
        self.offer_for(std::env::consts::OS, std::env::consts::ARCH)
    }

    fn offer_for(self, os: &str, arch: &str) -> Option<AcquisitionOffer> {
        let (asset, download_bytes) = match (os, arch) {
            ("linux", "x86_64") => self.linux,
            ("windows", "x86_64") => self.windows,
            _ => return None,
        };
        Some(AcquisitionOffer {
            name: self.name,
            author: CRAFT_AUTHOR,
            license: "MIT OR Apache-2.0",
            version: self.version,
            project_url: self.project_url,
            release_url: self.release_url,
            asset,
            download_bytes,
        })
    }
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
        let image = CapabilityGoal::ImageEdit
            .offer_for("windows", "x86_64")
            .unwrap();
        assert_eq!(image.name, "PhotoCraft");
        assert_eq!(image.author, CRAFT_AUTHOR);
        assert!(image.release_url.contains("photocraft"));
        assert_eq!(
            CapabilityGoal::from_key(CapabilityGoal::IMAGE_EDIT_KEY),
            Some(CapabilityGoal::ImageEdit)
        );
    }
}
