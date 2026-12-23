//! Gets the Oodle compression libraries from Epic Games.
//!
//! New World compresses many of its pak entries with Oodle, which is proprietary: it is licensed
//! under the [Unreal Engine EULA](https://www.unrealengine.com/eula) and may not be kept in this
//! repository. Epic publishes it with Unreal Engine instead. The build of `nw-pak` fetches what
//! it links from there, once per user.

mod library;

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use sha1::{Digest, Sha1};
use thiserror::Error;

pub use library::Library;

const SERVER: &str = "https://cdn.unrealengine.com/dependencies";
/// More than any pack here holds, packed or not.
const MAX_PACK_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum FetchError {
    #[error("could not run curl to download it: {0}")]
    Curl(#[source] io::Error),
    #[error("could not download {url}: {reason}")]
    Download { url: String, reason: String },
    #[error("could not unpack {url}: {source}")]
    Unpack { url: String, source: io::Error },
    #[error("{url} does not hold the expected library")]
    WrongContents { url: String },
    #[error("could not write {}: {source}", path.display())]
    Write { path: PathBuf, source: io::Error },
}

impl Library {
    /// Return the path of this library, downloading it unless an earlier call has.
    ///
    /// # Errors
    ///
    /// Returns [`FetchError`] when the download fails, is not the expected library, or cannot be
    /// written.
    pub fn fetch(&self) -> Result<PathBuf, FetchError> {
        let path = nw_filesystem::cache_dir()
            .join("oodle")
            .join(self.sha1)
            .join(self.file_name);
        if self.is_at(&path) {
            return Ok(path);
        }

        let url = format!("{SERVER}/{}", self.pack);
        let bytes = match self.extract(&download(&url)?) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err(FetchError::WrongContents { url }),
            Err(source) => return Err(FetchError::Unpack { url, source }),
        };
        match write(&path, &bytes) {
            Ok(()) => Ok(path),
            // Another build may have written it first and have it open.
            Err(_) if self.is_at(&path) => Ok(path),
            Err(source) => Err(FetchError::Write { path, source }),
        }
    }

    fn is_at(&self, path: &Path) -> bool {
        fs::read(path).is_ok_and(|bytes| self.matches(&bytes))
    }

    fn matches(&self, bytes: &[u8]) -> bool {
        let digest = Sha1::digest(bytes);
        let hex = digest.iter().map(|byte| format!("{byte:02x}"));
        hex.collect::<String>() == self.sha1
    }

    /// Take the library out of its gzip file, or `None` when it is not the right one.
    fn extract(&self, pack: &[u8]) -> io::Result<Option<Vec<u8>>> {
        let mut unpacked = Vec::new();
        flate2::read::GzDecoder::new(pack)
            .take(MAX_PACK_BYTES)
            .read_to_end(&mut unpacked)?;
        let library = unpacked.get(self.offset..self.offset + self.size);
        Ok(library
            .filter(|library| self.matches(library))
            .map(<[u8]>::to_vec))
    }
}

/// Download `url` with curl, which Windows, macOS and nearly every Linux come with. It brings
/// the system's certificates and proxy settings, and the result is checked against its hash.
fn download(url: &str) -> Result<Vec<u8>, FetchError> {
    let output = Command::new("curl")
        .args(["--fail", "--silent", "--show-error"])
        .args(["--retry", "3", "--max-time", "300"])
        .arg("--max-filesize")
        .arg(MAX_PACK_BYTES.to_string())
        .args(["--", url])
        .stdin(Stdio::null())
        .output()
        .map_err(FetchError::Curl)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        // The last line has the final error, after any about retries.
        let messages = String::from_utf8_lossy(&output.stderr);
        Err(FetchError::Download {
            url: url.to_owned(),
            reason: messages.lines().last().unwrap_or_default().to_owned(),
        })
    }
}

/// Write the whole file or nothing, so that no build links half a library.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBRARY: Library = Library {
        file_name: "library",
        pack: "",
        offset: 3,
        size: 3,
        // SHA-1 of "abc".
        sha1: "a9993e364706816aba3e25717850c26c9cd0d89d",
    };

    fn pack(contents: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(contents).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn a_library_is_cut_out_of_its_pack() {
        let library = LIBRARY.extract(&pack(b"---abc---")).unwrap();
        assert_eq!(library.as_deref(), Some(b"abc".as_slice()));
    }

    #[test]
    fn anything_but_the_expected_library_is_refused() {
        assert!(LIBRARY.extract(&pack(b"---abd---")).unwrap().is_none());
        assert!(LIBRARY.extract(&pack(b"---ab")).unwrap().is_none());
        assert!(LIBRARY.extract(b"<html>not found</html>").is_err());
    }

    #[test]
    fn writing_replaces_a_damaged_file_and_leaves_nothing_else() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("new/library");
        write(&path, b"ab").unwrap();
        assert!(!LIBRARY.is_at(&path));
        write(&path, b"abc").unwrap();
        assert!(LIBRARY.is_at(&path));
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
}
