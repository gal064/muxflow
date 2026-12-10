//! The voice models and their layout on disk (docs/mobile/voice-mode-plan.md §4.4).
//!
//! Voice mode runs two pinned models: the recognizer that transcribes and the
//! Piper voice that speaks. One consented provision downloads whichever are
//! missing, and voice is ready only when both are. The sidecar downloads and
//! verifies the files; this side owns their exact identity and what
//! "complete" means. A model's marker is written only after every one of its
//! files has matched its expected byte count and SHA-256.

use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tmux_agent_protocol::v1;

/// One file of a model, pinned by URL (at a fixed revision), size and digest.
#[derive(Debug)]
pub(crate) struct PinnedFile {
    pub(crate) url: &'static str,
    pub(crate) filename: &'static str,
    pub(crate) size: u64,
    pub(crate) sha256: &'static str,
}

/// A model the sidecar loads as one of its engines.
#[derive(Debug)]
pub(crate) struct Model {
    /// Its directory under `<cache>/models`.
    pub(crate) name: &'static str,
    /// The sidecar engine that loads it: `recognizer` or `voice`.
    pub(crate) engine: &'static str,
    pub(crate) revision: &'static str,
    /// The first file is the one the engine loads; the rest sit beside it.
    pub(crate) files: &'static [PinnedFile],
}

pub(crate) const RECOGNIZER: Model = Model {
    name: "cohere-transcribe-2.0-nano-q8_0",
    engine: "recognizer",
    revision: "e964315c3683c5c767418452ccce0819f455ac11",
    files: &[PinnedFile {
        url: "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf",
        filename: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        size: 527_797_280,
        sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
    }],
};

/// Piper's `hfc_male` voice; Piper reads its config from `<model>.json`.
pub(crate) const VOICE: Model = Model {
    name: "piper-en_US-hfc_male-medium",
    engine: "voice",
    revision: "7e394cbe8861b97c4b4bccbae60f2ce57dcd916f",
    files: &[
        PinnedFile {
            url: "https://huggingface.co/rhasspy/piper-voices/resolve/7e394cbe8861b97c4b4bccbae60f2ce57dcd916f/en/en_US/hfc_male/medium/en_US-hfc_male-medium.onnx",
            filename: "en_US-hfc_male-medium.onnx",
            size: 63_221_984,
            sha256: "e5c439ef26fa3a230a307f5dd96521ccfb9de16ea3796016920e6c7a624ef542",
        },
        PinnedFile {
            url: "https://huggingface.co/rhasspy/piper-voices/resolve/7e394cbe8861b97c4b4bccbae60f2ce57dcd916f/en/en_US/hfc_male/medium/en_US-hfc_male-medium.onnx.json",
            filename: "en_US-hfc_male-medium.onnx.json",
            size: 6_383,
            sha256: "1212ae4c83758e9479a63f71b6e408827990f643e0febcc11d408c664c66ffad",
        },
    ],
};

/// Everything voice mode loads, in load order.
pub(crate) const MODELS: [&Model; 2] = [&RECOGNIZER, &VOICE];

const COMPLETE_MARKER: &str = ".complete";
/// Recognizers retired by earlier model switches.
const OBSOLETE_MODEL_NAMES: [&str; 2] = [
    "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8",
    "parakeet-unified-en-0.6b-q8_0",
];
#[cfg(test)]
const FAKE_INTEGRITY_MARKER: &str = ".fake-integrity";

pub(crate) const PHASE_INSTALLING_RUNTIME: &str = "installing_runtime";
pub(crate) const PHASE_DOWNLOADING: &str = "downloading";
pub(crate) const PHASE_VERIFYING: &str = "verifying";
pub(crate) const PHASE_READY: &str = "ready";
pub(crate) const PHASE_FAILED: &str = "failed";

impl Model {
    pub(crate) fn download_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }

    /// Names every pinned file, so a pin bump makes the old download incomplete.
    fn marker(&self) -> String {
        self.files
            .iter()
            .map(|file| {
                format!(
                    "{}\n{}\n{}\n{}\n",
                    file.url, self.revision, file.size, file.sha256
                )
            })
            .collect()
    }
}

/// The `<cache>/models` directory and the models in it.
#[derive(Debug, Clone)]
pub(crate) struct Models {
    root: PathBuf,
}

#[derive(Debug)]
pub(crate) struct ProvisionLock(fs::File);

impl Drop for ProvisionLock {
    fn drop(&mut self) {
        // SAFETY: the descriptor is owned by this guard and remains open for
        // the entire advisory-lock lifetime.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

impl Models {
    pub(crate) fn in_cache(cache_dir: &Path) -> Self {
        Self {
            root: cache_dir.join("models"),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn dir(&self, model: &Model) -> PathBuf {
        self.root.join(model.name)
    }

    /// The file the model's engine loads.
    pub(crate) fn path(&self, model: &Model) -> PathBuf {
        self.dir(model).join(model.files[0].filename)
    }

    /// Every model is downloaded and verified.
    pub(crate) fn complete(&self) -> bool {
        MODELS.iter().all(|model| self.model_complete(model))
    }

    /// What a provision would download now.
    pub(crate) fn missing_bytes(&self) -> u64 {
        MODELS
            .iter()
            .filter(|model| !self.model_complete(model))
            .map(|model| model.download_bytes())
            .sum()
    }

    /// Status avoids re-hashing the models on every probe. Only the
    /// provisioner can create this exact marker, after hashing the completed
    /// download; the size check catches later truncation, and a load the
    /// sidecar refuses removes the model.
    fn model_complete(&self, model: &Model) -> bool {
        let dir = self.dir(model);
        fs::read_to_string(dir.join(COMPLETE_MARKER)).is_ok_and(|marker| marker == model.marker())
            && model.files.iter().all(|file| {
                fs::metadata(dir.join(file.filename))
                    .is_ok_and(|metadata| metadata.is_file() && metadata.len() == file.size)
            })
    }

    /// Re-hashes every model before a cold native load, and answers the first
    /// that fails. STATUS stays cheap, while a same-length file changed after
    /// provisioning cannot silently run.
    pub(crate) fn lock_and_verify(&self) -> io::Result<(ProvisionLock, Option<&'static Model>)> {
        let lock = self.try_lock()?;
        let rejected = MODELS
            .into_iter()
            .find(|model| !self.verify_unlocked(model));
        Ok((lock, rejected))
    }

    fn verify_unlocked(&self, model: &Model) -> bool {
        if !self.model_complete(model) {
            return false;
        }
        let dir = self.dir(model);
        #[cfg(test)]
        if dir.join(FAKE_INTEGRITY_MARKER).is_file() {
            return true;
        }
        model
            .files
            .iter()
            .all(|file| file_matches_sha256(&dir.join(file.filename), file.size, file.sha256))
    }

    /// Drops a model that failed verification or loading, so the next
    /// provision fetches it again rather than loading the same bad files.
    pub(crate) fn remove_locked(&self, _lock: &ProvisionLock, model: &Model) {
        let _ = fs::remove_dir_all(self.dir(model));
    }

    #[cfg(test)]
    pub(crate) fn remove(&self) {
        for model in MODELS {
            let _ = fs::remove_dir_all(self.dir(model));
        }
    }

    /// Reclaims files left by a force-killed sidecar, but only when no other
    /// process owns the shared provisioning lock.
    pub(crate) fn cleanup_partials(&self) -> io::Result<()> {
        let _lock = self.try_lock()?;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with(".partial-") && !name.starts_with(".extract-") {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    /// Removes the cache layouts made unreachable by earlier model switches.
    /// This is cleanup only; no code can load or provision them.
    pub(crate) fn remove_obsolete_model(&self) {
        for name in OBSOLETE_MODEL_NAMES {
            let _ = fs::remove_dir_all(self.root.join(name));
        }
    }

    fn try_lock(&self) -> io::Result<ProvisionLock> {
        fs::create_dir_all(&self.root)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(self.root.join(".provision.lock"))?;
        // SAFETY: flock only observes the valid descriptor owned by `file`.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ProvisionLock(file))
    }

    /// The header the sidecar's `load` needs for one model.
    pub(crate) fn load_header(&self, model: &Model) -> serde_json::Map<String, serde_json::Value> {
        let mut header = serde_json::Map::new();
        header.insert("op".into(), "load".into());
        header.insert("model".into(), model.engine.into());
        header.insert(
            "path".into(),
            self.path(model).to_string_lossy().into_owned().into(),
        );
        header
    }

    /// Downloads every model that is not complete, in one request.
    pub(crate) fn provision_header(&self) -> serde_json::Map<String, serde_json::Value> {
        let models: Vec<serde_json::Value> = MODELS
            .iter()
            .filter(|model| !self.model_complete(model))
            .map(|model| {
                let files: Vec<serde_json::Value> = model
                    .files
                    .iter()
                    .map(|file| {
                        serde_json::json!({
                            "url": file.url,
                            "filename": file.filename,
                            "size": file.size,
                            "sha256": file.sha256,
                        })
                    })
                    .collect();
                serde_json::json!({
                    "dir": self.dir(model).to_string_lossy(),
                    "marker": model.marker(),
                    "files": files,
                })
            })
            .collect();
        let mut header = serde_json::Map::new();
        header.insert("op".into(), "provision".into());
        header.insert(
            "root".into(),
            self.root.to_string_lossy().into_owned().into(),
        );
        header.insert("models".into(), models.into());
        header
    }

    /// Writes complete-looking models for tests.
    #[cfg(test)]
    pub(crate) fn write_fake_complete(&self) {
        for model in MODELS {
            let dir = self.dir(model);
            fs::create_dir_all(&dir).unwrap();
            for file in model.files {
                fs::File::create(dir.join(file.filename))
                    .unwrap()
                    .set_len(file.size)
                    .unwrap();
            }
            fs::write(dir.join(COMPLETE_MARKER), model.marker()).unwrap();
            fs::write(dir.join(FAKE_INTEGRITY_MARKER), b"").unwrap();
        }
    }
}

fn file_matches_sha256(path: &Path, expected_size: u64, expected_sha256: &str) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    if !metadata.is_file() || metadata.len() != expected_size {
        return false;
    }
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 128 * 1024];
    loop {
        let Ok(length) = file.read(&mut buffer) else {
            return false;
        };
        if length == 0 {
            break;
        }
        digest.update(&buffer[..length]);
    }
    format!("{:x}", digest.finalize()) == expected_sha256
}

pub(crate) fn progress(
    operation_id: &str,
    phase: &str,
    transferred_bytes: u64,
    total_bytes: u64,
    error: &str,
) -> v1::VoiceProvisionProgress {
    v1::VoiceProvisionProgress {
        operation_id: operation_id.to_owned(),
        phase: phase.to_owned(),
        transferred_bytes,
        total_bytes,
        error: error.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recognizer_marker_names_the_pinned_cohere_nano_download() {
        // A changed marker sends every set-up host back through consent and a
        // fresh download, so a pin bump must be deliberate.
        assert_eq!(
            RECOGNIZER.marker(),
            "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf\n\
             e964315c3683c5c767418452ccce0819f455ac11\n527797280\n\
             2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89\n"
        );
    }

    #[test]
    fn voice_is_complete_only_when_every_model_has_its_marker_and_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let models = Models::in_cache(dir.path());
        assert!(!models.complete());
        assert_eq!(
            models.missing_bytes(),
            RECOGNIZER.download_bytes() + VOICE.download_bytes()
        );
        models.write_fake_complete();
        assert!(models.complete());
        assert_eq!(models.missing_bytes(), 0);

        // A host set up before the voice existed: only the voice is missing.
        fs::remove_dir_all(models.dir(&VOICE)).unwrap();
        assert!(!models.complete());
        assert_eq!(models.missing_bytes(), VOICE.download_bytes());
        models.write_fake_complete();

        let config = models.dir(&VOICE).join(VOICE.files[1].filename);
        fs::File::create(&config)
            .unwrap()
            .set_len(VOICE.files[1].size - 1)
            .unwrap();
        assert!(!models.complete());
        models.write_fake_complete();
        fs::write(
            models.dir(&RECOGNIZER).join(COMPLETE_MARKER),
            "https://elsewhere",
        )
        .unwrap();
        assert!(!models.complete());
        models.remove();
        assert!(!models.dir(&RECOGNIZER).exists() && !models.dir(&VOICE).exists());
    }

    #[test]
    fn headers_load_each_engine_and_provision_only_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let models = Models::in_cache(dir.path());
        let load = models.load_header(&VOICE);
        assert_eq!(load["model"], "voice");
        assert_eq!(load["path"], models.path(&VOICE).to_string_lossy().as_ref());
        assert!(load["path"].as_str().unwrap().ends_with(".onnx"));

        let provision = models.provision_header();
        assert_eq!(provision["root"], models.root().to_string_lossy().as_ref());
        let listed = provision["models"].as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0]["marker"], RECOGNIZER.marker());
        assert_eq!(listed[0]["files"][0]["sha256"], RECOGNIZER.files[0].sha256);
        assert_eq!(listed[1]["files"].as_array().unwrap().len(), 2);

        models.write_fake_complete();
        fs::remove_dir_all(models.dir(&VOICE)).unwrap();
        let listed = models.provision_header()["models"].clone();
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(
            listed[0]["dir"],
            models.dir(&VOICE).to_string_lossy().as_ref()
        );
    }

    #[test]
    fn integrity_hashes_content_and_obsolete_cleanup_is_exact() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("model.gguf");
        fs::write(&file, b"abc").unwrap();
        assert!(file_matches_sha256(
            &file,
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        ));
        fs::write(&file, b"abd").unwrap();
        assert!(!file_matches_sha256(
            &file,
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        ));

        let models = Models::in_cache(dir.path());
        for name in OBSOLETE_MODEL_NAMES {
            fs::create_dir_all(models.root().join(name)).unwrap();
            fs::write(models.root().join(name).join("model.gguf"), b"old").unwrap();
        }
        models.write_fake_complete();
        fs::create_dir_all(models.root().join("keep-model")).unwrap();
        models.remove_obsolete_model();
        for name in OBSOLETE_MODEL_NAMES {
            assert!(!models.root().join(name).exists());
        }
        assert!(models.complete());
        assert!(models.root().join("keep-model").exists());
    }

    #[test]
    fn verification_names_the_model_that_failed_and_removes_only_it() {
        let dir = tempfile::tempdir().unwrap();
        let models = Models::in_cache(dir.path());
        models.write_fake_complete();
        fs::remove_file(models.dir(&VOICE).join(FAKE_INTEGRITY_MARKER)).unwrap();
        let (lock, rejected) = models.lock_and_verify().unwrap();
        let rejected = rejected.expect("zero-filled voice files cannot match their digest");
        assert_eq!(rejected.name, VOICE.name);
        models.remove_locked(&lock, rejected);
        assert!(!models.dir(&VOICE).exists());
        assert!(models.dir(&RECOGNIZER).exists());
    }

    #[test]
    fn provision_lock_serializes_verification_and_partial_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let models = Models::in_cache(dir.path());
        models.write_fake_complete();
        let (lock, rejected) = models.lock_and_verify().unwrap();
        assert!(rejected.is_none());
        assert_eq!(
            models.lock_and_verify().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        fs::write(models.root().join(".partial-dead-0"), b"half").unwrap();
        assert_eq!(
            models.cleanup_partials().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(lock);
        models.cleanup_partials().unwrap();
        assert!(!models.root().join(".partial-dead-0").exists());
    }
}
