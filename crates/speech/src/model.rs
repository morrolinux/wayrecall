//! The files of the speech model. They are too large to be embedded.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

pub const NAME: &str = "parakeet-tdt-0.6b-v3-int8";
/// A fixed revision, so that the content cannot change.
pub const SOURCE: &str = "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce";

pub const FEATURES: &str = "nemo128.onnx";
pub const ENCODER: &str = "encoder-model.int8.onnx";
pub const DECODER: &str = "decoder_joint-model.int8.onnx";
pub const VOCABULARY: &str = "vocab.txt";

pub struct ModelFile {
    pub name: &'static str,
    pub len: u64,
    sha256: &'static str,
}

pub const FILES: [ModelFile; 4] = [
    ModelFile {
        name: FEATURES,
        len: 139764,
        sha256: "a9fde1486ebfcc08f328d75ad4610c67835fea58c73ba57e3209a6f6cf019e9f",
    },
    ModelFile {
        name: ENCODER,
        len: 652183999,
        sha256: "6139d2fa7e1b086097b277c7149725edbab89cc7c7ae64b23c741be4055aff09",
    },
    ModelFile {
        name: DECODER,
        len: 18202004,
        sha256: "eea7483ee3d1a30375daedc8ed83e3960c91b098812127a0d99d1c8977667a70",
    },
    ModelFile {
        name: VOCABULARY,
        len: 93939,
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
    },
];

impl ModelFile {
    /// Whether it is the right file, to the last byte.
    pub fn verify(&self, path: &Path) -> Result<()> {
        let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 1 << 20];
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        ensure!(
            hex == self.sha256,
            "{} is not the expected file",
            path.display()
        );
        Ok(())
    }
}

/// Quick check that the model is there. Its content was verified when it was
/// installed.
pub fn check(dir: &Path) -> Result<()> {
    for file in &FILES {
        let len = std::fs::metadata(dir.join(file.name)).map(|m| m.len());
        ensure!(
            len.is_ok_and(|len| len == file.len),
            "the speech model is not installed"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_files_are_refused() {
        let path = std::env::temp_dir().join(format!("wayrecall-model-{}", std::process::id()));
        std::fs::write(&path, b"other").unwrap();
        let refused = FILES.iter().all(|f| f.verify(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(refused);
        assert!(check(Path::new("/nowhere")).is_err());
    }
}
