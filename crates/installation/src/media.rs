use std::io::Read;
use std::path::{Path, PathBuf};

use amafu_domain::node_image::NodeImage;
use amafu_interfaces::TrustedImageKeys;
use sha2::{Digest, Sha256};

const MEDIA_DIRECTORY: &str = "install";
const MANIFEST: &str = "node-image.json";
const IMAGE_BUNDLE: &str = "node-image.tar";
const BOOT_LOADER_BUNDLE: &str = "boot-loader.tar";
const IMAGE_KEYS: &str = "image-keys";
const ANSWERS: &str = "install.yaml";
const LOGS_DIRECTORY: &str = "logs";

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("the installer stick lacks {0}")]
    Missing(String),
    #[error("the installer stick is damaged: {0}")]
    Damaged(String),
    #[error("the image on the stick is not trusted: {0}")]
    Untrusted(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallMedia {
    root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedImage {
    pub image: NodeImage,
    pub image_keys: Vec<String>,
    pub image_bundle: PathBuf,
    pub boot_loader_bundle: PathBuf,
}

fn read(path: &Path) -> Result<Vec<u8>, MediaError> {
    std::fs::read(path).map_err(|_| MediaError::Missing(path.display().to_string()))
}

fn digest_of(path: &Path) -> Result<(String, u64), MediaError> {
    let mut file = std::fs::File::open(path).map_err(|_| MediaError::Missing(path.display().to_string()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut size = 0_u64;
    loop {
        let read = file.read(&mut buffer).map_err(|error| MediaError::Damaged(error.to_string()))?;
        if read == 0 {
            return Ok((hex::encode(hasher.finalize()), size));
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
}

impl InstallMedia {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.join(MEDIA_DIRECTORY).join(name)
    }

    #[must_use]
    pub fn answers(&self) -> PathBuf {
        self.root.join(ANSWERS)
    }

    #[must_use]
    pub fn logs(&self) -> PathBuf {
        self.root.join(LOGS_DIRECTORY)
    }

    pub fn verify(&self) -> Result<VerifiedImage, MediaError> {
        let image: NodeImage = serde_json::from_slice(&read(&self.file(MANIFEST))?)
            .map_err(|error| MediaError::Damaged(format!("the image manifest: {error}")))?;
        let keys_text = String::from_utf8(read(&self.file(IMAGE_KEYS))?)
            .map_err(|_| MediaError::Damaged(String::from("the image keys are not text")))?;
        let image_keys: Vec<String> =
            keys_text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect();
        TrustedImageKeys::from_hexadecimal(image_keys.iter().map(String::as_str))
            .map_err(|error| MediaError::Untrusted(error.to_string()))?
            .verify(&image)
            .map_err(|error| MediaError::Untrusted(error.to_string()))?;
        let image_bundle = self.file(IMAGE_BUNDLE);
        let (digest, size) = digest_of(&image_bundle)?;
        if digest != image.digest.hexadecimal() || size != image.size_bytes {
            return Err(MediaError::Damaged(String::from("the image does not match its signed manifest")));
        }
        let boot_loader_bundle = self.file(BOOT_LOADER_BUNDLE);
        if !boot_loader_bundle.is_file() {
            return Err(MediaError::Missing(boot_loader_bundle.display().to_string()));
        }
        Ok(VerifiedImage { image, image_keys, image_bundle, boot_loader_bundle })
    }
}
