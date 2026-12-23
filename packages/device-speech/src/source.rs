use std::io;
use std::path::PathBuf;

/// Where the models' files come from: the APK's assets on the phone, a folder elsewhere.
pub trait ModelSource: Send + Sync {
    /// The whole file `name`, a relative path with `/`.
    ///
    /// # Errors
    /// It is not there, or could not be read.
    fn read(&self, name: &str) -> io::Result<Vec<u8>>;
}

/// The models in a folder, as `scripts/device_models.py` leaves them.
#[derive(Debug)]
pub struct Folder(pub PathBuf);

impl ModelSource for Folder {
    fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        let path = self.0.join(name);
        std::fs::read(&path)
            .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
    }
}
