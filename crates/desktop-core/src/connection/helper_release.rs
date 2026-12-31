//! Helpers for hosts whose OS or architecture differs from this desktop's.
//!
//! A package carries only its own helper. The release this desktop was built
//! from publishes every target's helper, gzipped, with a `helpers.json` that
//! gives each one's SHA-256 and size. The first install onto a host of another
//! kind downloads that target's helper once and keeps it in the cache directory
//! under the release tag. The tag, not the version, names the release:
//! `v0.2.0-rc.1` and `v0.2.0-ios` both build version 0.2.0.
//!
//! A build without a release tag (development, local packages) has nothing to
//! download, so it needs `ADE_HOST_HELPER_<TARGET>_PATH` for such hosts.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Set by the release workflow when it builds a package.
const RELEASE_TAG: Option<&str> = option_env!("MUXFLOW_RELEASE_TAG");
const DOWNLOAD_PREFIX: &str = "https://github.com/gal064/muxflow/releases/download/";
const MANIFEST: &str = "helpers.json";
const MANIFEST_SCHEMA: u32 = 1;
const MANIFEST_LIMIT_BYTES: u64 = 64 * 1024;
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A whole helper download, so a stalled link fails rather than hangs.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// gzip's worst case on incompressible input is a few bytes per 16 KiB block.
const GZIP_SLACK_BYTES: u64 = 1024 * 1024;

/// The digest of the helper this desktop's release publishes for `target`,
/// without downloading the helper itself.
pub(super) fn released_digest(target: &str) -> Result<String, String> {
    let release = Release::current(target)?;
    Ok(release.manifest()?.entry(target)?.sha256.clone())
}

/// The release's helper for `target`, downloaded on first use.
pub(super) fn released_helper(target: &str) -> Result<PathBuf, String> {
    Release::current(target)?.helper(target)
}

#[derive(Debug, Deserialize)]
struct Manifest {
    schema: u32,
    tag: String,
    helpers: BTreeMap<String, Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    /// The gzipped helper's file name in the release.
    asset: String,
    /// SHA-256 and size of the helper itself, after decompression.
    sha256: String,
    size: u64,
}

impl Manifest {
    fn parse(body: &[u8], tag: &str) -> Result<Self, String> {
        let manifest: Manifest = serde_json::from_slice(body)
            .map_err(|error| format!("unreadable {MANIFEST}: {error}"))?;
        if manifest.schema != MANIFEST_SCHEMA {
            return Err(format!(
                "{MANIFEST} has schema {}, this desktop reads {MANIFEST_SCHEMA}",
                manifest.schema
            ));
        }
        if manifest.tag != tag {
            return Err(format!(
                "{MANIFEST} is for release {}, not {tag}",
                manifest.tag
            ));
        }
        for (target, asset) in &manifest.helpers {
            let plain_name = !asset.asset.is_empty()
                && !asset.asset.starts_with('.')
                && !asset.asset.contains(['/', '\\', '?', '#', '%']);
            let digest = asset.sha256.len() == 64
                && asset
                    .sha256
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
            if !plain_name || !digest || asset.size == 0 {
                return Err(format!("{MANIFEST} has an invalid {target} entry"));
            }
        }
        Ok(manifest)
    }

    fn entry(&self, target: &str) -> Result<&Asset, String> {
        self.helpers
            .get(target)
            .ok_or_else(|| format!("release {} publishes no {target} helper", self.tag))
    }
}

struct Release {
    tag: String,
    /// The release's download URL, ending in `/`.
    base_url: String,
    /// This release's cache directory; its siblings are other releases'.
    cache: PathBuf,
}

impl Release {
    fn current(target: &str) -> Result<Self, String> {
        let Some(tag) = RELEASE_TAG else {
            return Err(format!(
                "This development build has no release to download the {target} helper from. \
                 Set {} to a helper built from the same sources.",
                super::helper::override_variable(target)
            ));
        };
        // MUXFLOW_HELPER_RELEASE_URL points a test at a local copy of a release.
        let base_url = std::env::var("MUXFLOW_HELPER_RELEASE_URL")
            .map(|url| format!("{}/", url.trim_end_matches('/')))
            .unwrap_or_else(|_| format!("{DOWNLOAD_PREFIX}{tag}/"));
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .ok_or("HOME is not set")?;
        Ok(Self {
            tag: tag.to_owned(),
            base_url,
            cache: helper_cache_root(Path::new(&home)).join(tag),
        })
    }

    fn manifest(&self) -> Result<Manifest, String> {
        let cached = self.cache.join(MANIFEST);
        if let Ok(body) = fs::read(&cached)
            && let Ok(manifest) = Manifest::parse(&body, &self.tag)
        {
            return Ok(manifest);
        }
        let body = self
            .fetch_manifest()
            .map_err(|error| self.download_error(MANIFEST, &error))?;
        let manifest = Manifest::parse(&body, &self.tag)?;
        // Best effort: an unwritable cache costs a fetch next time, not the check.
        let _ = self
            .prepare_cache()
            .and_then(|()| write_atomically(&cached, &mut body.as_slice(), 0o644));
        Ok(manifest)
    }

    fn helper(&self, target: &str) -> Result<PathBuf, String> {
        let manifest = self.manifest()?;
        let asset = manifest.entry(target)?;
        let path = self.cache.join(format!("muxflow-host-{target}"));
        if file_digest(&path).is_ok_and(|digest| digest == asset.sha256) {
            return Ok(path);
        }
        let url = format!("{}{}", self.base_url, asset.asset);
        let body = agent(DOWNLOAD_TIMEOUT)
            .get(&url)
            .call()
            .map_err(|error| self.download_error(&format!("{target} helper"), &error.to_string()))?
            .into_body()
            .into_with_config()
            .limit(asset.size + GZIP_SLACK_BYTES)
            .reader();
        let mut verified = VerifiedReader::new(GzDecoder::new(body), asset);
        write_atomically(&path, &mut verified, 0o755)
            .map_err(|error| self.download_error(&format!("{target} helper"), &error))?;
        Ok(path)
    }

    fn fetch_manifest(&self) -> Result<Vec<u8>, String> {
        agent(MANIFEST_TIMEOUT)
            .get(&format!("{}{MANIFEST}", self.base_url))
            .call()
            .map_err(|error| error.to_string())?
            .body_mut()
            .with_config()
            .limit(MANIFEST_LIMIT_BYTES)
            .read_to_vec()
            .map_err(|error| error.to_string())
    }

    /// Creates this release's directory and drops every other release's: a
    /// desktop only ever installs its own release's helpers.
    fn prepare_cache(&self) -> Result<(), String> {
        fs::create_dir_all(&self.cache).map_err(|error| error.to_string())?;
        if let Some(root) = self.cache.parent()
            && let Ok(entries) = fs::read_dir(root)
        {
            for entry in entries.flatten() {
                if entry.path() != self.cache {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
        Ok(())
    }

    fn download_error(&self, what: &str, error: &str) -> String {
        format!(
            "couldn't get the {what} from the Muxflow {} release: {error}",
            self.tag
        )
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(timeout))
        .build()
        .into()
}

fn helper_cache_root(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    return home.join("Library/Caches/dev.muxflow.desktop/helpers");
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("muxflow").join("helpers");
    }
    #[cfg(not(target_os = "macos"))]
    home.join(".cache/muxflow/helpers")
}

/// Passes the decompressed helper through, and fails the read that ends it
/// unless it has exactly the published size and digest. So only a verified
/// helper is ever renamed into the cache.
struct VerifiedReader<'a, R> {
    inner: R,
    asset: &'a Asset,
    hasher: Sha256,
    read: u64,
}

impl<'a, R: Read> VerifiedReader<'a, R> {
    fn new(inner: R, asset: &'a Asset) -> Self {
        Self {
            inner,
            asset,
            hasher: Sha256::new(),
            read: 0,
        }
    }
}

impl<R: Read> Read for VerifiedReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = self.inner.read(buffer)?;
        self.read += length as u64;
        if self.read > self.asset.size {
            return Err(io::Error::other(format!(
                "the helper is larger than the published {} bytes",
                self.asset.size
            )));
        }
        self.hasher.update(&buffer[..length]);
        if length == 0 {
            if self.read != self.asset.size {
                return Err(io::Error::other(format!(
                    "the helper is {} bytes, not the published {}",
                    self.read, self.asset.size
                )));
            }
            let digest = format!("{:x}", self.hasher.clone().finalize());
            if digest != self.asset.sha256 {
                return Err(io::Error::other(
                    "the helper does not match its published SHA-256",
                ));
            }
        }
        Ok(length)
    }
}

/// Writes `source` beside `path` and renames it into place, so a reader never
/// sees a partial file and a failed write leaves nothing behind.
fn write_atomically(path: &Path, source: &mut impl Read, mode: u32) -> Result<(), String> {
    let directory = path.parent().ok_or("cache path has no parent")?;
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let partial = directory.join(format!(".partial-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = File::create(&partial)?;
        io::copy(source, &mut file)?;
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        #[cfg(not(unix))]
        let _ = mode;
        file.sync_all()?;
        fs::rename(&partial, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result.map_err(|error| error.to_string())
}

fn file_digest(path: &Path) -> io::Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    use flate2::{Compression, write::GzEncoder};

    use super::*;

    const TAG: &str = "v9.9.9-rc.1";
    const HELPER: &[u8] = b"\x7fELF pretend helper bytes";

    fn sha256(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn manifest(tag: &str, sha256: &str, size: usize) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "tag": tag,
            "version": "9.9.9",
            "protocolMajor": 5,
            "helpers": {
                "linux-aarch64": {
                    "asset": "muxflow-host-9.9.9-linux-aarch64.gz",
                    "sha256": sha256,
                    "size": size,
                }
            }
        }))
        .unwrap()
    }

    /// Serves `files` by name over HTTP and counts the requests.
    fn serve(files: Vec<(&'static str, Vec<u8>)>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header == "\r\n" || header.is_empty() {
                        break;
                    }
                }
                counted.fetch_add(1, Ordering::SeqCst);
                let name = request.split(' ').nth(1).unwrap().trim_start_matches('/');
                match files.iter().find(|(file, _)| *file == name) {
                    Some((_, body)) => {
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .unwrap();
                        stream.write_all(body).unwrap();
                    }
                    None => {
                        write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    }
                }
            }
        });
        (url, requests)
    }

    fn release(base_url: String, root: &Path) -> Release {
        Release {
            tag: TAG.into(),
            base_url,
            cache: root.join(TAG),
        }
    }

    #[test]
    fn a_published_helper_is_downloaded_verified_and_then_reused() {
        let (url, requests) = serve(vec![
            ("helpers.json", manifest(TAG, &sha256(HELPER), HELPER.len())),
            ("muxflow-host-9.9.9-linux-aarch64.gz", gzip(HELPER)),
        ]);
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("v1.0.0")).unwrap();
        let release = release(url, root.path());

        let path = release.helper("linux-aarch64").unwrap();
        assert_eq!(fs::read(&path).unwrap(), HELPER);
        assert_eq!(
            {
                #[cfg(unix)]
                {
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777
                }
                #[cfg(not(unix))]
                {
                    0o755
                }
            },
            0o755
        );
        assert!(
            !root.path().join("v1.0.0").exists(),
            "another release's cache is dropped"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);

        assert_eq!(release.helper("linux-aarch64").unwrap(), path);
        assert_eq!(
            release
                .manifest()
                .unwrap()
                .entry("linux-aarch64")
                .unwrap()
                .sha256,
            sha256(HELPER)
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            2,
            "the cache answers without the network"
        );
    }

    #[test]
    fn a_helper_that_does_not_match_the_manifest_is_refused_and_not_kept() {
        let (url, _) = serve(vec![
            (
                "helpers.json",
                manifest(TAG, &sha256(b"other"), HELPER.len()),
            ),
            ("muxflow-host-9.9.9-linux-aarch64.gz", gzip(HELPER)),
        ]);
        let root = tempfile::tempdir().unwrap();
        let release = release(url, root.path());
        let error = release.helper("linux-aarch64").unwrap_err();
        assert!(
            error.contains("does not match its published SHA-256"),
            "{error}"
        );
        let left: Vec<_> = fs::read_dir(root.path().join(TAG))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["helpers.json"]);
    }

    #[test]
    fn a_helper_of_another_size_is_refused() {
        let (url, _) = serve(vec![
            (
                "helpers.json",
                manifest(TAG, &sha256(HELPER), HELPER.len() - 1),
            ),
            ("muxflow-host-9.9.9-linux-aarch64.gz", gzip(HELPER)),
        ]);
        let root = tempfile::tempdir().unwrap();
        let error = release(url, root.path())
            .helper("linux-aarch64")
            .unwrap_err();
        assert!(error.contains("larger than the published"), "{error}");
    }

    #[test]
    fn an_unreachable_release_names_the_release_and_the_helper() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        drop(listener);
        let root = tempfile::tempdir().unwrap();
        let error = release(url, root.path())
            .helper("linux-aarch64")
            .unwrap_err();
        assert!(
            error.starts_with(&format!(
                "couldn't get the helpers.json from the Muxflow {TAG} release"
            )),
            "{error}"
        );
    }

    /// Written by `release/helpers-manifest.mjs`; its test checks the same file.
    #[test]
    fn the_release_manifest_publishes_every_supported_host() {
        let body = include_str!("../../../../release/helpers-manifest.fixture.json");
        let manifest = Manifest::parse(body.as_bytes(), "v1.2.3-rc.1").unwrap();
        for (os, architecture) in [
            ("Linux", "x86_64"),
            ("Linux", "aarch64"),
            ("Darwin", "arm64"),
        ] {
            let target = super::super::helper::helper_target(os, architecture).unwrap();
            manifest.entry(&target).unwrap();
        }
        assert_eq!(manifest.helpers.len(), 3);
    }

    #[test]
    fn a_manifest_for_another_release_or_with_unsafe_names_is_refused() {
        let digest = sha256(HELPER);
        assert_eq!(
            Manifest::parse(&manifest("v1.0.0", &digest, 1), TAG).unwrap_err(),
            format!("helpers.json is for release v1.0.0, not {TAG}")
        );
        let mut unsafe_name: serde_json::Value =
            serde_json::from_slice(&manifest(TAG, &digest, 1)).unwrap();
        unsafe_name["helpers"]["linux-aarch64"]["asset"] = "../../evil".into();
        assert_eq!(
            Manifest::parse(&serde_json::to_vec(&unsafe_name).unwrap(), TAG).unwrap_err(),
            "helpers.json has an invalid linux-aarch64 entry"
        );
        assert!(Manifest::parse(&manifest(TAG, "ABC", 1), TAG).is_err());
        let entry = Manifest::parse(&manifest(TAG, &digest, 1), TAG).unwrap();
        assert_eq!(
            entry.entry("macos-aarch64").unwrap_err(),
            format!("release {TAG} publishes no macos-aarch64 helper")
        );
    }
}
