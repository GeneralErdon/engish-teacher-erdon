//! The models in a folder (`vt_device_speech::Folder`), as `scripts/device_models.py` leaves them:
//! the measurement and the desktop read them this way, the phone from the APK's assets.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use vt_device_speech::{Folder, ModelSource};

/// A folder of its own under Cargo's scratch space for tests, emptied on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("device-speech-{name}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("a scratch folder");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_nested_name_is_read_whole() {
    let scratch = Scratch::new("nested");
    let voices = scratch.0.join("kokoro/voices");
    fs::create_dir_all(&voices).expect("the voices' folder");
    let bytes: Vec<u8> = (0..=255).cycle().take(3_000).collect();
    fs::write(voices.join("af_heart.bin"), &bytes).expect("a voice");
    fs::write(scratch.0.join("kokoro/quantized.onnx"), b"model").expect("a model");

    let folder = Folder(scratch.0.clone());

    let voice = folder.read("kokoro/voices/af_heart.bin");
    assert_eq!(voice.expect("the voice"), bytes);
    let model = folder.read("kokoro/quantized.onnx");
    assert_eq!(model.expect("the model"), b"model");
}

#[test]
fn a_missing_file_is_an_error_naming_its_path() {
    let scratch = Scratch::new("missing");
    let folder = Folder(scratch.0.clone());

    let error = folder
        .read("moonshine-tiny/encoder.onnx")
        .expect_err("there is no such file");

    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    let path = scratch.0.join("moonshine-tiny/encoder.onnx");
    let message = error.to_string();
    assert!(
        message.contains(&path.display().to_string()),
        "{message:?} does not name {}",
        path.display()
    );
}
