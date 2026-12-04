//! `luminescent fetch`: the pinned release's assets in `.luminescent/`
//! (gitignored), checked against its `SHA256SUMS` and `manifest.json`, and
//! `.luminescent/lakehouse.ts` written from them.
//!
//! ```text
//! .luminescent/
//!   lakehouse.ts                  neon.ts imports it
//!   v0.0.6/manifest.json
//!   v0.0.6/SHA256SUMS
//!   v0.0.6/dist/<slug>/           a function's unpacked zip: index.mjs, native/
//!   v0.0.6/dist/<slug>.sha256     the zip it was unpacked from
//! ```

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::manifest::{MANIFEST, Manifest, SUMS, is_plain_name, is_sha256};
use crate::render::{LAKEHOUSE_TS, lakehouse_ts};

/// The directory `fetch` owns, under the deploy repository.
pub const STATE_DIR: &str = ".luminescent";

/// Where a release's assets come from.
#[async_trait]
pub trait ReleaseSource: Send + Sync {
    /// The asset `name`'s bytes.
    async fn get(&self, name: &str) -> anyhow::Result<Vec<u8>>;
    /// Where, for messages.
    fn describe(&self) -> String;
}

/// A GitHub release's assets: `https://github.com/<repo>/releases/download/v<version>/<name>`.
pub struct GithubRelease {
    client: reqwest::Client,
    base: String,
}

impl GithubRelease {
    /// The release `v<version>` of `repository` (`owner/name`).
    pub fn new(repository: &str, version: &str) -> anyhow::Result<Self> {
        let base = std::env::var("LUMINESCENT_RELEASE_BASE_URL")
            .ok()
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| format!("https://github.com/{repository}/releases/download"));
        let client = reqwest::Client::builder()
            .user_agent(concat!("luminescent/", env!("LUMINESCENT_RELEASE")))
            .build()?;
        Ok(GithubRelease {
            client,
            base: format!("{}/v{version}", base.trim_end_matches('/')),
        })
    }
}

#[async_trait]
impl ReleaseSource for GithubRelease {
    async fn get(&self, name: &str) -> anyhow::Result<Vec<u8>> {
        let url = format!("{}/{name}", self.base);
        let response = self
            .client
            .get(&url)
            .send()
            .await
            .with_context(|| format!("downloading {url}"))?;
        let status = response.status();
        ensure!(status.is_success(), "downloading {url}: {status}");
        Ok(response
            .bytes()
            .await
            .with_context(|| format!("downloading {url}"))?
            .to_vec())
    }

    fn describe(&self) -> String {
        self.base.clone()
    }
}

/// A directory holding a release's assets, as `just release-assets` leaves
/// them (`target/release-assets/`).
pub struct DirRelease(pub PathBuf);

#[async_trait]
impl ReleaseSource for DirRelease {
    async fn get(&self, name: &str) -> anyhow::Result<Vec<u8>> {
        let path = self.0.join(name);
        std::fs::read(&path).with_context(|| format!("reading {}", path.display()))
    }

    fn describe(&self) -> String {
        self.0.display().to_string()
    }
}

/// `SHA256SUMS` (`sha256sum`'s format): asset name → sha256.
pub fn parse_sums(text: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let mut sums = BTreeMap::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (sum, name) = line
            .split_once("  ")
            .or_else(|| line.split_once(" *"))
            .with_context(|| format!("SHA256SUMS line {}: not `<sha256>  <name>`", i + 1))?;
        ensure!(
            is_sha256(sum),
            "SHA256SUMS line {}: '{sum}' is not a sha256",
            i + 1
        );
        ensure!(
            is_plain_name(name),
            "SHA256SUMS line {}: '{name}' is not a file name",
            i + 1
        );
        ensure!(
            sums.insert(name.to_owned(), sum.to_owned()).is_none(),
            "SHA256SUMS lists {name} twice"
        );
    }
    Ok(sums)
}

/// The sha256 of `bytes`, in hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Check `bytes` against `SHA256SUMS`, and against `expected` (the manifest's
/// sum) when given.
pub fn verify(
    name: &str,
    bytes: &[u8],
    sums: &BTreeMap<String, String>,
    expected: Option<&str>,
) -> anyhow::Result<()> {
    let actual = sha256_hex(bytes);
    let listed = sums
        .get(name)
        .with_context(|| format!("{name} is not in the release's SHA256SUMS"))?;
    ensure!(
        *listed == actual,
        "{name}: sha256 {actual} doesn't match SHA256SUMS ({listed})"
    );
    if let Some(expected) = expected {
        ensure!(
            expected == actual,
            "{name}: sha256 {actual} doesn't match manifest.json ({expected})"
        );
    }
    Ok(())
}

/// A fetched release.
#[derive(Debug)]
pub struct Fetched {
    pub manifest: Manifest,
    /// `.luminescent/v<version>`, under the deploy repository.
    pub dir: PathBuf,
    /// Each deployed function's `source`, relative to the deploy repository.
    pub sources: BTreeMap<String, String>,
    /// The env `lakehouse.ts` leaves out until its functions' URLs are known
    /// (`<slug>.<VAR>`; see [`render`](crate::render)).
    pub pending: Vec<String>,
}

impl Fetched {
    /// Write `lakehouse.ts` under `root` again, its `${<SLUG>_FUNCTION_URL}`
    /// references resolved from `urls` (a branch's function URLs by slug).
    /// Returns, and keeps, what is still pending.
    pub fn render(
        &mut self,
        root: &Path,
        config: &Config,
        urls: &BTreeMap<String, String>,
    ) -> anyhow::Result<&[String]> {
        let rendered = lakehouse_ts(&self.manifest, config, &self.sources, urls)?;
        std::fs::write(root.join(LAKEHOUSE_TS), rendered.ts)?;
        self.pending = rendered.pending;
        Ok(&self.pending)
    }

    /// The function `slug`'s `source`, as a path under `root`.
    pub fn source(&self, root: &Path, slug: &str) -> Option<PathBuf> {
        self.sources.get(slug).map(|s| root.join(s))
    }
}

/// What `fetch` did with each function, for its report.
#[derive(Debug, PartialEq, Eq)]
pub enum Got {
    Downloaded,
    Cached,
    Local,
}

/// Fetch `config`'s release from `source` into `<root>/.luminescent/` and
/// write `lakehouse.ts`. `bundles` holds locally built `dist/`s
/// (`<bundles>/<slug>/index.mjs`), used in place of the release's zips.
/// Idempotent: a function already unpacked from the same zip isn't fetched
/// again.
pub async fn fetch(
    root: &Path,
    config: &Config,
    source: &dyn ReleaseSource,
    bundles: Option<&Path>,
) -> anyhow::Result<(Fetched, BTreeMap<String, Got>)> {
    let version = config.release.version();
    let state = root.join(STATE_DIR);
    let dir = state.join(format!("v{version}"));
    std::fs::create_dir_all(dir.join("dist"))
        .with_context(|| format!("creating {}", dir.display()))?;
    // Ignored even in a repository whose .gitignore misses it.
    std::fs::write(state.join(".gitignore"), "*\n")?;

    let sums_text = source.get(SUMS).await?;
    let sums = parse_sums(std::str::from_utf8(&sums_text).context("SHA256SUMS is not UTF-8")?)?;
    let manifest_bytes = source.get(MANIFEST).await?;
    verify(MANIFEST, &manifest_bytes, &sums, None)?;
    let manifest = crate::manifest::parse(&manifest_bytes)?;
    ensure!(
        manifest.version == version,
        "{} is release {}, but deploy.toml pins {version}",
        source.describe(),
        manifest.version
    );
    std::fs::write(dir.join(SUMS), &sums_text)?;
    std::fs::write(dir.join(MANIFEST), &manifest_bytes)?;

    let mut sources = BTreeMap::new();
    let mut got = BTreeMap::new();
    for slug in config.deployed(&manifest)? {
        if let Some(local) = bundles.map(|b| b.join(slug))
            && local.is_dir()
        {
            ensure!(
                local.join("index.mjs").is_file() || local.join("index.js").is_file(),
                "{}: a function's dist/ has an index.mjs",
                local.display()
            );
            sources.insert(slug.to_owned(), relative(root, &local));
            got.insert(slug.to_owned(), Got::Local);
            continue;
        }
        let asset = &manifest.functions[slug].asset;
        let unpacked = dir.join("dist").join(slug);
        let marker = dir.join("dist").join(format!("{slug}.sha256"));
        let cached = unpacked.is_dir()
            && std::fs::read_to_string(&marker).is_ok_and(|s| s.trim() == asset.sha256);
        if cached {
            got.insert(slug.to_owned(), Got::Cached);
        } else {
            let zip = source.get(&asset.name).await?;
            ensure!(
                zip.len() as u64 == asset.size,
                "{}: {} bytes, manifest.json says {}",
                asset.name,
                zip.len(),
                asset.size
            );
            verify(&asset.name, &zip, &sums, Some(&asset.sha256))?;
            unpack(&zip, &unpacked).with_context(|| format!("unpacking {}", asset.name))?;
            std::fs::write(&marker, format!("{}\n", asset.sha256))?;
            got.insert(slug.to_owned(), Got::Downloaded);
        }
        sources.insert(slug.to_owned(), relative(root, &unpacked));
    }

    let mut fetched = Fetched {
        manifest,
        dir,
        sources,
        pending: Vec::new(),
    };
    fetched.render(root, config, &BTreeMap::new())?;
    Ok((fetched, got))
}

/// Unpack a function zip into `dest`, replacing it. Entries must stay inside
/// `dest`, and the zip must hold an `index.mjs` at its root.
pub fn unpack(zip: &[u8], dest: &Path) -> anyhow::Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip))?;
    let parent = dest.parent().context("no parent directory")?;
    let staging = parent.join(format!(
        ".{}.partial",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unpack")
    ));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            bail!("zip entry '{}' leaves the directory", entry.name());
        };
        let path = staging.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = std::fs::File::create(&path)?;
        std::io::copy(&mut entry, &mut out)?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode & 0o755))?;
        }
    }
    if !staging.join("index.mjs").is_file() && !staging.join("index.js").is_file() {
        std::fs::remove_dir_all(&staging)?;
        bail!("no index.mjs at the zip's root");
    }
    if dest.exists() {
        std::fs::remove_dir_all(dest)?;
    }
    std::fs::rename(&staging, dest)?;
    Ok(())
}

/// `path` relative to `root` (with `/`), or as given when it isn't under it.
fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Mutex;

    /// An in-memory release; records what was asked of it.
    #[derive(Default)]
    pub(crate) struct MemRelease {
        pub assets: BTreeMap<String, Vec<u8>>,
        pub gets: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ReleaseSource for MemRelease {
        async fn get(&self, name: &str) -> anyhow::Result<Vec<u8>> {
            self.gets.lock().unwrap().push(name.to_owned());
            self.assets
                .get(name)
                .cloned()
                .with_context(|| format!("no asset {name}"))
        }
        fn describe(&self) -> String {
            "memory".into()
        }
    }

    pub(crate) fn function_zip(slug: &str) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = Default::default();
            w.add_directory("native/", opts).unwrap();
            w.start_file(format!("native/{slug}.node"), opts).unwrap();
            w.write_all(b"\x7fELF").unwrap();
            w.start_file("index.mjs", opts).unwrap();
            w.write_all(format!("// {slug}\n").as_bytes()).unwrap();
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    /// A release `version` of `slugs`, built like scripts/manifest.ts builds one.
    pub(crate) fn release(version: &str, slugs: &[&str]) -> MemRelease {
        let real: serde_json::Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/manifest-v0.0.6.json"))
                .unwrap();
        let mut assets = BTreeMap::new();
        let mut functions = serde_json::Map::new();
        for slug in slugs {
            let zip = function_zip(slug);
            let name = format!("{slug}-{version}-linux-arm64.zip");
            let mut f = real["functions"]
                .get(*slug)
                .cloned()
                .unwrap_or_else(|| real["functions"]["headwaters"].clone());
            f["asset"] =
                serde_json::json!({ "name": name, "sha256": sha256_hex(&zip), "size": zip.len() });
            functions.insert(slug.to_string(), f);
            assets.insert(name, zip);
        }
        let manifest = serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1, "version": version, "commit": "0123456789abcdef",
            "upstreams": {}, "functions": functions, "cli": {},
        }))
        .unwrap();
        assets.insert(MANIFEST.into(), manifest);
        let sums: String = assets
            .iter()
            .map(|(n, b)| format!("{}  {n}\n", sha256_hex(b)))
            .collect();
        assets.insert(SUMS.into(), sums.into_bytes());
        MemRelease {
            assets,
            ..Default::default()
        }
    }

    pub(crate) fn config(version: &str) -> Config {
        Config::parse(&format!(
            "schema = 1\n[release]\nversion = \"{version}\"\n[web]\norigin = \"https://pages.example.com\"\n"
        ))
        .unwrap()
    }

    #[test]
    fn parses_the_real_sums() {
        let sums = parse_sums(include_str!("../tests/fixtures/SHA256SUMS-v0.0.6")).unwrap();
        assert_eq!(sums.len(), 9);
        let manifest = include_bytes!("../tests/fixtures/manifest-v0.0.6.json");
        verify(MANIFEST, manifest, &sums, None).unwrap();
    }

    #[test]
    fn rejects_bad_sums() {
        assert!(parse_sums("nothex  a.zip\n").is_err());
        assert!(parse_sums(&format!("{}  ../a.zip\n", "0".repeat(64))).is_err());
        assert!(parse_sums(&format!("{0}  a\n{0}  a\n", "0".repeat(64))).is_err());
        let sums = parse_sums(&format!("{}  a.zip\n", sha256_hex(b"a"))).unwrap();
        verify("a.zip", b"a", &sums, None).unwrap();
        let e = verify("a.zip", b"b", &sums, None).unwrap_err();
        assert!(e.to_string().contains("doesn't match SHA256SUMS"), "{e}");
        let e = verify("b.zip", b"b", &sums, None).unwrap_err();
        assert!(
            e.to_string().contains("not in the release's SHA256SUMS"),
            "{e}"
        );
        let e = verify("a.zip", b"a", &sums, Some(&sha256_hex(b"x"))).unwrap_err();
        assert!(e.to_string().contains("doesn't match manifest.json"), "{e}");
    }

    #[tokio::test]
    async fn fetches_unpacks_and_caches() {
        let root = tempfile::tempdir().unwrap();
        let rel = release("1.2.3", &["headwaters", "authz"]);
        let (fetched, got) = fetch(root.path(), &config("1.2.3"), &rel, None)
            .await
            .unwrap();
        assert!(got.values().all(|g| *g == Got::Downloaded), "{got:?}");
        assert_eq!(fetched.sources["authz"], ".luminescent/v1.2.3/dist/authz");
        let dist = root.path().join(".luminescent/v1.2.3/dist/headwaters");
        assert!(dist.join("index.mjs").is_file());
        assert!(dist.join("native/headwaters.node").is_file());
        let ts = std::fs::read_to_string(root.path().join(LAKEHOUSE_TS)).unwrap();
        assert!(
            ts.contains("\".luminescent/v1.2.3/dist/headwaters\""),
            "{ts}"
        );

        // Again: nothing but the manifest and sums is downloaded.
        rel.gets.lock().unwrap().clear();
        let (_, got) = fetch(root.path(), &config("1.2.3"), &rel, None)
            .await
            .unwrap();
        assert!(got.values().all(|g| *g == Got::Cached), "{got:?}");
        assert_eq!(*rel.gets.lock().unwrap(), [SUMS, MANIFEST]);
    }

    #[tokio::test]
    async fn refuses_tampered_assets() {
        let root = tempfile::tempdir().unwrap();
        let mut rel = release("1.2.3", &["headwaters"]);
        let zip = rel
            .assets
            .get_mut("headwaters-1.2.3-linux-arm64.zip")
            .unwrap();
        let last = zip.len() - 1;
        zip[last] ^= 1;
        let e = fetch(root.path(), &config("1.2.3"), &rel, None)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("doesn't match SHA256SUMS"), "{e}");
        assert!(
            !root
                .path()
                .join(".luminescent/v1.2.3/dist/headwaters")
                .exists()
        );

        let mut rel = release("1.2.3", &["headwaters"]);
        rel.assets.insert(MANIFEST.into(), b"{}".to_vec());
        let e = fetch(root.path(), &config("1.2.3"), &rel, None)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("manifest.json"), "{e}");
    }

    #[tokio::test]
    async fn refuses_another_version() {
        let root = tempfile::tempdir().unwrap();
        let rel = release("1.2.4", &["headwaters"]);
        let e = fetch(root.path(), &config("1.2.3"), &rel, None)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("pins 1.2.3"), "{e}");
    }

    #[tokio::test]
    async fn uses_local_bundles() {
        let root = tempfile::tempdir().unwrap();
        let bundles = root.path().join("bundles");
        std::fs::create_dir_all(bundles.join("authz")).unwrap();
        std::fs::write(bundles.join("authz/index.mjs"), "").unwrap();
        let rel = release("1.2.3", &["headwaters", "authz"]);
        let (fetched, got) = fetch(root.path(), &config("1.2.3"), &rel, Some(&bundles))
            .await
            .unwrap();
        assert_eq!(got["authz"], Got::Local);
        assert_eq!(got["headwaters"], Got::Downloaded);
        assert_eq!(fetched.sources["authz"], "bundles/authz");
        assert!(
            !rel.gets
                .lock()
                .unwrap()
                .iter()
                .any(|g| g.starts_with("authz-"))
        );
    }

    #[test]
    fn unpack_refuses_escapes_and_missing_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut buf = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            w.start_file("../evil", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.finish().unwrap();
        }
        assert!(unpack(buf.get_ref(), &dir.path().join("x")).is_err());
        let mut buf = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            w.start_file("other.js", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.finish().unwrap();
        }
        let e = unpack(buf.get_ref(), &dir.path().join("x")).unwrap_err();
        assert!(e.to_string().contains("index.mjs"), "{e}");
    }
}
