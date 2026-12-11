//! Deploy to an Xbox console over the Xbox Device Portal (XDP), from this computer only.
//!
//! Nothing here runs inside the UWP sandbox the game ships in: this is launcher (PC) code
//! talking to `https://<console>:11443` on the home network, with the Device Portal user and
//! password the player set in Dev Home (HTTP Basic). The upload writes only into the app's
//! `LocalState` folder on the console, which is the game's `LocalFolder` once running.
//!
//! Endpoints and wire formats follow Microsoft's own Windows Device Portal wrapper
//! (`AppDeployment`, `AppFileExplorer`, `TaskManager`): packages install in one
//! multipart POST (main, dependencies, certificate; each part named after its file),
//! install state is polled until its `Success` body says done (204 while installing),
//! files upload to `api/filesystem/apps/file` with `knownfolderid`/`path`/
//! `packagefullname` in the query (no separate mkdir: the path creates the folders),
//! and apps launch through `api/taskmanager/app` with base64 `appid`/`package` form
//! fields. The package's full name, family and app id are resolved from the portal's
//! installed-package list.
//!
//! The portal serves a self-signed certificate for the console's IP address, which no
//! normal chain/host validation accepts; `portal_agent` is the only agent in the launcher
//! that relaxes that (see the comment there).

use base64::Engine;
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The Device Portal's HTTPS port on a console.
pub const DEFAULT_PORT: u16 = 11443;
/// `GET`: device information (the wizard's first check).
pub const DEVICE_INFO_PATH: &str = "/api/os/deviceinfo";
/// `POST` multipart: install packages (main, dependencies, certificate in one body,
/// each part named after its file; `?package=` names the main package file).
pub const PACKAGE_INSTALL_PATH: &str = "/api/app/packagemanager/package";
/// `GET`: installed packages, to resolve a package's full name on the console.
pub const PACKAGES_PATH: &str = "/api/app/packagemanager/packages";
/// `GET`: install progress after [`PACKAGE_INSTALL_PATH`]: 204 while installing,
/// 200 with a `Success` body when finished (the portal's own client polls this).
pub const PACKAGE_STATE_PATH: &str = "/api/app/packagemanager/state";
/// `POST` multipart: upload one file into a known folder (`knownfolderid`, `path`
/// and `packagefullname` ride in the query; the part is named after the file).
pub const FILE_UPLOAD_PATH: &str = "/api/filesystem/apps/file";
/// `POST` form: launch an installed app (`appid` and `package`, base64 encoded).
pub const APP_LAUNCH_PATH: &str = "/api/taskmanager/app";
/// The resources folder name the game looks for inside its `LocalFolder`
/// (the client's `resolve_resources_dir`): the assets tree goes up under it,
/// extracted - the console cannot unzip an archive for the game.
pub const RESOURCES_DIR_NAME: &str = "horizon-26.3";
/// The remote file name the zipped assets are uploaded as, inside `LocalState`
/// (only for manual portal transfers; the wizard uploads the tree itself).
pub const ASSETS_ARCHIVE_NAME: &str = "assets.zip";
/// How long `install_package` waits for the portal to report a finished install.
pub const INSTALL_POLL_TIMEOUT: Duration = Duration::from_secs(900);
/// Between install-state polls.
pub const INSTALL_POLL_INTERVAL: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------------
// Configuration and pure URL builders (tested without any console).

/// Where a console's Device Portal is, and whose app the files are for.
#[derive(Clone, Debug)]
pub struct XdpConfig {
    /// The console's address as the player sees it in Dev Home: an IP or a name,
    /// without scheme or port (a leading `https://` and a `:port` are stripped).
    pub host: String,
    /// [`DEFAULT_PORT`] unless the portal was moved.
    pub port: u16,
    /// The Device Portal user name (Dev Home's), for HTTP Basic.
    pub username: String,
    /// The Device Portal password, for HTTP Basic.
    pub password: String,
    /// The package's Identity Name (the manifest `Name`, e.g. `HorizonUWP`): used to
    /// find it in the portal's installed-package list, which resolves the full name,
    /// family and app id the upload/launch calls need.
    pub package_family: String,
}

impl XdpConfig {
    pub fn new(
        host: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
        package_family: impl Into<String>,
    ) -> Self {
        Self {
            host: normalize_host(&host.into()),
            port: DEFAULT_PORT,
            username: username.into(),
            password: password.into(),
            package_family: package_family.into(),
        }
    }

    /// The portal's base URL, `https://host:port`.
    pub fn base_url(&self) -> String {
        format!("https://{}:{}", bracket_host(&self.host), self.port)
    }
}

/// A host as typed by a player: drop a scheme, a trailing path and any `:port`
/// (the port is [`XdpConfig::port`]'s to carry).
pub fn normalize_host(host: &str) -> String {
    let host = host.trim();
    let host = host.strip_prefix("https://").unwrap_or(host);
    let host = host.strip_prefix("http://").unwrap_or(host);
    let host = host.split('/').next().unwrap_or(host);
    if host.starts_with('[') {
        // `[ipv6]:port`: keep everything up to the closing bracket.
        return match host.find(']') {
            Some(end) => host[..=end].to_string(),
            None => host.to_string(),
        };
    }
    // One `:` is a port; several mean a bare IPv6 address, which stays whole.
    if host.matches(':').count() == 1 {
        host.split(':').next().unwrap_or(host).to_string()
    } else {
        host.to_string()
    }
}

fn bracket_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// Percent-encode everything but RFC 3986 unreserved characters, for a query value.
pub fn url_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            byte => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The HTTP Basic credential for the portal user: `Basic base64(user:password)`.
pub fn basic_auth_header(username: &str, password: &str) -> String {
    let token = base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
    format!("Basic {token}")
}

pub fn device_info_url(base: &str) -> String {
    format!("{base}{DEVICE_INFO_PATH}")
}

pub fn package_install_url(base: &str, package_name: &str) -> String {
    format!(
        "{base}{PACKAGE_INSTALL_PATH}?package={}",
        url_encode(package_name)
    )
}

pub fn packages_url(base: &str) -> String {
    format!("{base}{PACKAGES_PATH}")
}

pub fn package_state_url(base: &str) -> String {
    format!("{base}{PACKAGE_STATE_PATH}")
}

/// Filesystem upload URL: known folder, sub-path (leading `/`) and the package's
/// full name ride in the query, as the portal's own client sends them.
pub fn file_upload_url(base: &str, sub_path: &str, package_full_name: &str) -> String {
    format!(
        "{base}{FILE_UPLOAD_PATH}?knownfolderid=LocalAppData&path={}&packagefullname={}",
        url_encode(sub_path),
        url_encode(package_full_name)
    )
}

pub fn launch_app_url(base: &str) -> String {
    format!("{base}{APP_LAUNCH_PATH}")
}

/// The folder part of a `LocalState` remote path, as the filesystem API's `path`
/// query value (leading `/`): `LocalAppData/<family>/LocalState/<dirs>/<file>`
/// becomes `/LocalState/<dirs>`. A path without a LocalState segment keeps its
/// parent folder under `/LocalState`.
pub fn local_state_sub_path(remote_path: &str) -> String {
    let rel = remote_path.replace('\\', "/");
    let after = rel
        .split("/LocalState/")
        .nth(1)
        .map(str::to_string)
        .unwrap_or_else(|| rel.trim_start_matches('/').to_string());
    let dir = match after.rsplit_once('/') {
        Some((dir, _file)) => dir,
        None => "",
    };
    if dir.is_empty() {
        "/LocalState".to_string()
    } else {
        format!("/LocalState/{dir}")
    }
}

/// The portal's `Hex64Encode`: plain base64 of the UTF-8 bytes, as the launch
/// form fields (`appid`/`package`) carry it.
pub fn hex64_encode(text: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(text)
}

/// A remote path inside the app's `LocalState`, relative parts kept and made safe:
/// backslashes become slashes, leading slashes go, and `..` (which would walk out of
/// `LocalState`) is refused. An empty relative path is `LocalState` itself.
pub fn clean_remote_rel(rel: &str) -> Result<String, String> {
    let mut parts: Vec<&str> = Vec::new();
    let normalized = rel.replace('\\', "/");
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("'{rel}' would leave the app's LocalState folder.")),
            part => parts.push(part),
        }
    }
    Ok(parts.join("/"))
}

/// The File Explorer path of `rel` inside the app's `LocalState`:
/// `LocalAppData/<package family>/LocalState/<rel>`. Medium/low confidence spelling —
/// the known-folder prefix is the part a real console may spell differently.
pub fn local_state_path(package_family: &str, rel: &str) -> Result<String, String> {
    if package_family.trim().is_empty() {
        return Err("No package family name: the Xbox build's family name is needed.".into());
    }
    let rel = clean_remote_rel(rel)?;
    let root = format!(
        "LocalAppData/{}/LocalState",
        package_family.trim().trim_matches('/')
    );
    Ok(if rel.is_empty() { root } else { format!("{root}/{rel}") })
}

/// What the portal answers at [`DEVICE_INFO_PATH`], in the handful of spellings seen
/// across portal versions (matched case-insensitively).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: Option<String>,
    pub platform: Option<String>,
    pub os_version: Option<String>,
}

fn json_field<'a>(value: &'a serde_json::Value, names: &[&str]) -> Option<&'a str> {
    let object = value.as_object()?;
    for (key, field) in object {
        if names.iter().any(|n| key.eq_ignore_ascii_case(n)) {
            if let Some(text) = field.as_str() {
                let text = text.trim();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

pub fn parse_device_info(value: &serde_json::Value) -> DeviceInfo {
    DeviceInfo {
        name: json_field(value, &["DeviceName", "name", "deviceName", "Device"]).map(str::to_owned),
        platform: json_field(value, &["PlatformName", "platform", "Platform"]).map(str::to_owned),
        os_version: json_field(value, &["OSVersion", "osVersion", "Version"]).map(str::to_owned),
    }
}

/// One installed package as the portal lists it (`api/app/packagemanager/packages`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstalledPackage {
    /// Manifest Identity Name (e.g. `HorizonUWP`).
    pub name: String,
    /// Full name (e.g. `HorizonUWP_0.1.0.0_x64_<publisher hash>`).
    pub full_name: String,
    /// Package family name (`<name>_<publisher hash>`).
    pub family: String,
    /// Package-relative app id (the manifest Application Id, e.g. `App`).
    pub app_id: String,
}

pub fn parse_installed_packages(value: &serde_json::Value) -> Vec<InstalledPackage> {
    fn field(entry: &serde_json::Value, names: &[&str]) -> String {
        json_field(entry, names).unwrap_or_default().to_string()
    }
    let Some(list) = value
        .as_object()
        .and_then(|object| {
            object
                .iter()
                .find(|(key, _)| {
                    key.eq_ignore_ascii_case("InstalledPackages")
                        || key.eq_ignore_ascii_case("Packages")
                })
                .and_then(|(_, field)| field.as_array())
        })
        .or_else(|| value.as_array())
    else {
        return Vec::new();
    };
    list.iter()
        .map(|entry| InstalledPackage {
            name: field(entry, &["Name", "name"]),
            full_name: field(entry, &["PackageFullName", "FullName", "fullName"]),
            family: field(entry, &["PackageFamilyName", "FamilyName", "familyName"]),
            app_id: field(entry, &["PackageRelativeId", "AppId", "appId"]),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Progress.

/// Bytes sent of a body being uploaded, and the percentage the wizard shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub sent: u64,
    pub total: u64,
}

impl Progress {
    pub fn new(sent: u64, total: u64) -> Self {
        Self { sent, total }
    }

    pub fn percent(&self) -> u8 {
        percent_of(self.sent, self.total)
    }
}

/// `sent` of `total` as a percentage, clamped to 100; an empty body is 0.
pub fn percent_of(sent: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let percent = (sent as u128 * 100 / total as u128).min(100);
    percent as u8
}

/// Wraps the reader a request body is pulled from and reports each read, so the
/// percentage follows bytes actually leaving this computer. Reports at most once
/// per percentage point (and once at the end).
/// A reader that counts what was pulled through it and calls `report`.
struct Counting<'a> {
    inner: Box<dyn Read + Send + 'a>,
    total: u64,
    sent: u64,
    last_percent: u8,
    report: &'a mut (dyn FnMut(Progress) + Send),
}

impl Read for Counting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.sent += read as u64;
        let progress = Progress::new(self.sent, self.total);
        let percent = progress.percent();
        if percent != self.last_percent || read == 0 {
            self.last_percent = percent;
            (self.report)(progress);
        }
        Ok(read)
    }
}

// ---------------------------------------------------------------------------
// Zipping assets (item 55): the archive's root is the folder's content.

/// What [`zip_assets`] wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZipReport {
    /// Files put in the archive.
    pub entries: usize,
    /// Sum of the files' sizes before compression.
    pub uncompressed_bytes: u64,
    /// The archive's size on disk.
    pub compressed_bytes: u64,
}

/// Zips the *content* of `src_dir` into `dest_zip` (deflate): `src_dir/a.txt` and
/// `src_dir/sub/b.txt` become `a.txt` and `sub/b.txt` at the archive's root, with no
/// wrapping folder, ready to upload to the app's `LocalState`. Order is sorted, symlinks
/// are skipped, and empty folders get their own entry.
pub fn zip_assets(src_dir: &Path, dest_zip: &Path) -> Result<ZipReport, String> {
    if !src_dir.is_dir() {
        return Err(format!("{} is not a folder.", src_dir.display()));
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut empty_dirs: Vec<String> = Vec::new();
    walk_assets(src_dir, src_dir, &mut files, &mut empty_dirs)?;
    if let Some(parent) = dest_zip.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let part = dest_zip.with_extension("zip-part");
    let mut uncompressed = 0u64;
    let made = (|| -> Result<(), String> {
        let mut zip = zip::ZipWriter::new(
            fs::File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?,
        );
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(true);
        for dir in &empty_dirs {
            zip.add_directory(dir.as_str(), options)
                .map_err(|e| e.to_string())?;
        }
        for (name, path) in &files {
            uncompressed += fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
            zip.start_file(name.as_str(), options)
                .map_err(|e| e.to_string())?;
            let mut file =
                fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            io::copy(&mut file, &mut zip).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        zip.finish().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = made {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    fs::rename(&part, dest_zip).map_err(|e| format!("{}: {e}", dest_zip.display()))?;
    let compressed_bytes = fs::metadata(dest_zip).map(|m| m.len()).unwrap_or(0);
    Ok(ZipReport {
        entries: files.len(),
        uncompressed_bytes: uncompressed,
        compressed_bytes,
    })
}

fn walk_assets(
    root: &Path,
    dir: &Path,
    files: &mut Vec<(String, PathBuf)>,
    empty_dirs: &mut Vec<String>,
) -> Result<(), String> {
    let read = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let rel = |path: &Path| -> String {
        path.strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    };
    if entries.is_empty() && dir != root {
        empty_dirs.push(rel(dir));
        return Ok(());
    }
    for entry in entries {
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| format!("{}: {e}", path.display()))?;
        if kind.is_symlink() {
            continue;
        } else if kind.is_dir() {
            walk_assets(root, &path, files, empty_dirs)?;
        } else if kind.is_file() {
            files.push((rel(&path), path));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Multipart bodies, built by hand (ureq has no multipart feature here): a pure
// byte builder for small bodies and tests, and a streaming reader for files.

/// One part of a multipart body built by [`build_multipart`].
pub enum MultipartPart<'a> {
    Field { name: &'a str, value: &'a str },
    File {
        field: &'a str,
        filename: &'a str,
        content_type: &'a str,
        data: &'a [u8],
    },
}

/// A name or file name inside a header: quotes and line breaks cannot be allowed
/// to break out of the header, so they become `_`.
pub fn multipart_escape(text: &str) -> String {
    text.chars()
        .map(|c| if matches!(c, '"' | '\r' | '\n' | '\\') { '_' } else { c })
        .collect()
}

fn field_header(boundary: &str, name: &str, value: &str) -> Vec<u8> {
    format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n",
        multipart_escape(name),
        value
    )
    .into_bytes()
}

fn file_header(boundary: &str, field: &str, filename: &str, content_type: &str) -> Vec<u8> {
    format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
        multipart_escape(field),
        multipart_escape(filename),
        content_type
    )
    .into_bytes()
}

fn closing_boundary(boundary: &str) -> Vec<u8> {
    format!("--{boundary}--\r\n").into_bytes()
}

/// A whole multipart body in memory (fields then files, in the order given).
pub fn build_multipart(boundary: &str, parts: &[MultipartPart<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        match part {
            MultipartPart::Field { name, value } => out.extend(field_header(boundary, name, value)),
            MultipartPart::File {
                field,
                filename,
                content_type,
                data,
            } => {
                out.extend(file_header(boundary, field, filename, content_type));
                out.extend_from_slice(data);
                out.extend_from_slice(b"\r\n");
            }
        }
    }
    out.extend(closing_boundary(boundary));
    out
}

/// A boundary no file can contain by accident: time and process based.
pub fn multipart_boundary() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("horizon-xdp-{}-{nanos:x}", std::process::id())
}

/// Reads a list of segments back to back (headers, then the file, then the end mark).
struct SegmentReader {
    segments: VecDeque<Box<dyn Read + Send>>,
}

impl Read for SegmentReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.segments.front_mut() {
                None => return Ok(0),
                Some(front) => {
                    let read = front.read(buf)?;
                    if read == 0 {
                        self.segments.pop_front();
                        continue;
                    }
                    return Ok(read);
                }
            }
        }
    }
}

/// Streaming multipart for whole files, one part per file named after the file
/// itself (`name="<file>"; filename="<file>"`) — the shape the portal's package
/// install (main, dependencies, certificate in one body) and file upload expect.
fn multipart_files_stream(
    boundary: &str,
    files: &[PathBuf],
) -> Result<(SegmentReader, u64), String> {
    let mut total = 0u64;
    let mut segments: VecDeque<Box<dyn Read + Send>> = VecDeque::new();
    for file_path in files {
        let file = fs::File::open(file_path)
            .map_err(|e| format!("{}: {e}", file_path.display()))?;
        let file_len = file.metadata().map_err(|e| e.to_string())?.len();
        let filename = file_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into());
        let header = file_header(boundary, &filename, &filename, "application/octet-stream");
        total += header.len() as u64 + file_len + 2; // the CRLF after the file data
        segments.push_back(Box::new(io::Cursor::new(header)));
        segments.push_back(Box::new(file));
        segments.push_back(Box::new(io::Cursor::new(b"\r\n".to_vec())));
    }
    let closing = closing_boundary(boundary);
    total += closing.len() as u64;
    segments.push_back(Box::new(io::Cursor::new(closing)));
    Ok((SegmentReader { segments }, total))
}

// ---------------------------------------------------------------------------
// Which packages in a folder install first (item 51).

fn extension_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// A dependency package: a VCLibs runtime `.appx` (its name says so), which the
/// portal must install before the app that needs it.
pub fn is_dependency_package(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name.contains("vclibs") && matches!(extension_of(path).as_str(), "appx" | "msix")
}

/// Every dependency package beside `main` in its folder, sorted by name.
pub fn dependency_packages(folder: &Path, main: &Path) -> Vec<PathBuf> {
    let main_name = main.file_name().map(|n| n.to_os_string());
    // The packaged build nests them under Dependencies/x64; a loose folder keeps
    // them beside the package. Both spellings are looked in.
    let mut dirs = vec![folder.to_path_buf()];
    for sub in ["Dependencies", "Dependencies/x64"] {
        let nested = folder.join(sub);
        if nested.is_dir() {
            dirs.push(nested);
        }
    }
    let mut found: Vec<PathBuf> = Vec::new();
    for dir in &dirs {
        found.extend(
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && is_dependency_package(p))
                .filter(|p| {
                    main_name.is_none() || p.file_name().map(|n| n.to_os_string()) != main_name
                }),
        );
    }
    found.sort();
    found.dedup();
    found
}

/// The signing certificate beside a package, when there is one: the portal takes
/// it as one more part of the install body (the CI artifact carries it).
pub fn find_certificate(input: &Path, main: &Path) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if input.is_dir() {
        dirs.push(input.to_path_buf());
    }
    if let Some(parent) = main.parent() {
        dirs.push(parent.to_path_buf());
    }
    if input.is_file() {
        if let Some(parent) = input.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    let mut found: Vec<PathBuf> = Vec::new();
    for dir in &dirs {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cer"))
                {
                    found.push(path);
                }
            }
        }
    }
    found.sort();
    found.into_iter().next()
}

/// The one package to install from a folder: bundles first, then `.msix`, then
/// `.appx`, never a VCLibs dependency; the first name in sorted order wins.
pub fn find_main_package(folder: &Path) -> Result<PathBuf, String> {
    if !folder.is_dir() {
        return Err(format!("{} is not a folder.", folder.display()));
    }
    let rank = |path: &Path| match extension_of(path).as_str() {
        "msixbundle" | "appxbundle" => 0,
        "msix" => 1,
        "appx" => 2,
        _ => 3,
    };
    let mut found: Vec<PathBuf> = fs::read_dir(folder)
        .map_err(|e| format!("{}: {e}", folder.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && rank(p) < 3 && !is_dependency_package(p))
        .collect();
    found.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    found
        .into_iter()
        .next()
        .ok_or_else(|| format!("No .msix or .appx package in {}.", folder.display()))
}

/// `(dependencies, main)` for a package file or the folder holding it: a file's
/// dependencies are its VCLibs siblings; a folder's main is [`find_main_package`].
pub fn resolve_packages(input: &Path) -> Result<(Vec<PathBuf>, PathBuf), String> {
    if input.is_file() {
        let folder = input.parent().unwrap_or_else(|| Path::new("."));
        return Ok((dependency_packages(folder, input), input.to_path_buf()));
    }
    let main = find_main_package(input)?;
    Ok((dependency_packages(input, &main), main))
}

/// What an install-state answer says, however the portal spells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallState {
    Done,
    Failed(String),
    /// Still installing, with the portal's percentage when it gives one.
    Running(Option<u8>),
    Unknown,
}

pub fn install_state_status(value: &serde_json::Value) -> InstallState {
    let word = json_field(value, &["State", "state", "Status", "status"])
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    let detail = json_field(
        value,
        &[
            "CodeText",
            "codeText",
            "Reason",
            "reason",
            "Message",
            "message",
            "Error",
            "error",
        ],
    )
    .unwrap_or("the portal reported a failed install")
    .to_string();
    // The portal's own state shape: {"Code":..,"CodeText":..,"Reason":..,"Success":bool},
    // polled as HTTP 204 while installing and 200 with this body when finished.
    if let Some(success) = value
        .as_object()
        .and_then(|object| {
            object
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("Success"))
        })
        .and_then(|(_, field)| field.as_bool())
    {
        return if success {
            InstallState::Done
        } else {
            InstallState::Failed(detail)
        };
    }
    if word.contains("fail") || word.contains("error") {
        return InstallState::Failed(detail);
    }
    if word.contains("complete")
        || word.contains("success")
        || word.contains("installed")
        || word.contains("done")
    {
        return InstallState::Done;
    }
    let progress = ["Progress", "Percent", "Percentage"]
        .iter()
        .find_map(|name| {
            value.as_object().and_then(|object| {
                object
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .and_then(|(_, field)| {
                        field
                            .as_f64()
                            .or_else(|| field.as_str().and_then(|s| s.parse::<f64>().ok()))
                    })
            })
        })
        .map(|n| n.round().clamp(0., 100.) as u8);
    if !word.is_empty() || progress.is_some() {
        InstallState::Running(progress)
    } else {
        InstallState::Unknown
    }
}

// ---------------------------------------------------------------------------
// The client and the trait the wizard drives.

/// What the wizard needs from a portal, so its steps can be tested against a fake
/// and run against the real thing. Progress is reported in bytes of the body
/// currently being sent.
pub trait XboxPortal {
    /// `GET /api/os/deviceinfo`: is this an Xbox, and which one?
    fn reachable(&self) -> Result<DeviceInfo, String>;

    /// Install one `.appx`/`.msix` file (multipart), waiting for the portal to
    /// finish installing it before returning.
    fn install_package(
        &self,
        package: &Path,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String>;

    /// Install a package file or folder: its VCLibs dependency first, then the
    /// package itself (see [`resolve_packages`]).
    fn install_package_folder(
        &self,
        input: &Path,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String> {
        let (dependencies, main) = resolve_packages(input)?;
        for dependency in &dependencies {
            self.install_package(dependency, progress)?;
        }
        self.install_package(&main, progress)
    }

    /// Send one local file to one remote path through the File Explorer API.
    fn upload_file(
        &self,
        local: &Path,
        remote_path: &str,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String>;

    /// Send every file under `local_dir` to `remote_dir`, creating folders as
    /// needed; progress is over the whole tree's bytes.
    fn upload_tree(
        &self,
        local_dir: &Path,
        remote_dir: &str,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String>;

    /// Ask the portal to launch the installed app.
    fn launch_app(&self, package_family: &str) -> Result<(), String>;
}

/// The real client: ureq against `https://host:11443`, Basic auth, no proxy (the
/// console is on the home network, never through a proxy).
pub struct DevicePortalClient {
    config: XdpConfig,
    agent: ureq::Agent,
    poll_interval: Duration,
    poll_timeout: Duration,
    /// The installed package resolved from the portal's list, once (full name,
    /// family and app id drive the upload and launch calls).
    resolved: std::sync::OnceLock<InstalledPackage>,
}

impl DevicePortalClient {
    pub fn new(config: XdpConfig) -> Self {
        Self {
            agent: portal_agent(),
            config,
            poll_interval: INSTALL_POLL_INTERVAL,
            poll_timeout: INSTALL_POLL_TIMEOUT,
            resolved: std::sync::OnceLock::new(),
        }
    }

    pub fn config(&self) -> &XdpConfig {
        &self.config
    }

    /// The installed package matching `name` (the manifest Identity Name in
    /// `XdpConfig::package_family`), resolved once from the portal's package list.
    fn installed_package(&self, name: &str) -> Result<&InstalledPackage, String> {
        if let Some(package) = self.resolved.get() {
            return Ok(package);
        }
        let url = packages_url(&self.config.base_url());
        let response = self.done(self.request("GET", &url).call())?;
        let text = response.into_string().map_err(|e| e.to_string())?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("The Xbox's answer was not understood: {e}"))?;
        let package = parse_installed_packages(&value)
            .into_iter()
            .find(|package| package.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                format!(
                    "{name} is not installed on the Xbox yet. Install it first, then send the assets."
                )
            })?;
        // Another thread may have resolved it meanwhile; the stored one wins.
        let _ = self.resolved.set(package);
        Ok(self.resolved.get().expect("just set"))
    }

    fn request(&self, method: &str, url: &str) -> ureq::Request {
        self.agent
            .request(method, url)
            .set("Authorization", &basic_auth_header(&self.config.username, &self.config.password))
            .set("Accept", "application/json")
    }

    /// A call's outcome: any 2xx is fine; failures name the status, never the path.
    fn done(&self, result: Result<ureq::Response, ureq::Error>) -> Result<ureq::Response, String> {
        match result {
            Ok(response) if (200..300).contains(&response.status()) => Ok(response),
            Ok(response) => Err(format!("The Xbox answered {}.", response.status())),
            Err(ureq::Error::Status(code, _)) => {
                Err(format!("The Xbox answered {code}."))
            }
            Err(ureq::Error::Transport(t)) => {
                Err(format!("No connection to the Xbox at {}: {t}", self.config.host))
            }
        }
    }

    /// After a 202, poll the install state until the portal says done. Best effort:
    /// if the state endpoint never answers (its path is the least certain one here),
    /// the accepted POST is taken as the answer rather than failing an install that
    /// may have worked; once it has answered once, its word counts and a timeout
    /// waiting for "done" is an error.
    fn wait_for_install(&self) -> Result<(), String> {
        let base = self.config.base_url();
        let url = package_state_url(&base);
        let deadline = std::time::Instant::now() + self.poll_timeout;
        let mut answered = false;
        let mut missed = 0u32;
        loop {
            match self.done(self.request("GET", &url).call()) {
                Ok(response) => {
                    missed = 0;
                    answered = true;
                    let text = response.into_string().unwrap_or_default();
                    let value: serde_json::Value =
                        serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
                    match install_state_status(&value) {
                        InstallState::Done => return Ok(()),
                        InstallState::Failed(detail) => return Err(detail),
                        InstallState::Running(_) | InstallState::Unknown => {}
                    }
                }
                Err(_) => {
                    missed += 1;
                    if !answered && missed >= 3 {
                        return Ok(());
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                return Err(
                    "The Xbox did not finish installing in time. Check the app on the console."
                        .into(),
                );
            }
            std::thread::sleep(self.poll_interval);
        }
    }

    /// One multipart POST with every file (main first, then dependencies and the
    /// certificate; each part named after its file, `?package=` naming the main
    /// file), then poll the state endpoint until the portal reports done.
    fn install_packages(
        &self,
        files: &[PathBuf],
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String> {
        let Some(main) = files.first() else {
            return Err("No package to install.".into());
        };
        let main_name = main
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let boundary = multipart_boundary();
        let (stream, total) = multipart_files_stream(&boundary, files)?;
        let url = package_install_url(&self.config.base_url(), &main_name);
        let counting = Counting {
            inner: Box::new(stream),
            total,
            sent: 0,
            last_percent: 0,
            report: progress,
        };
        self.done(
            self.request("POST", &url)
                .set(
                    "Content-Type",
                    &format!("multipart/form-data; boundary={boundary}"),
                )
                .set("Content-Length", &total.to_string())
                .send(counting),
        )?;
        self.wait_for_install()
    }
}

impl XboxPortal for DevicePortalClient {
    fn reachable(&self) -> Result<DeviceInfo, String> {
        let url = device_info_url(&self.config.base_url());
        let response = self.done(self.request("GET", &url).call())?;
        let text = response.into_string().map_err(|e| e.to_string())?;
        let value: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("The Xbox's answer was not understood: {e}"))?;
        Ok(parse_device_info(&value))
    }

    fn install_package(
        &self,
        package: &Path,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String> {
        if !package.is_file() {
            return Err(format!("{} is not a package file.", package.display()));
        }
        let files = [package.to_path_buf()];
        self.install_packages(&files, progress)
    }

    fn install_package_folder(
        &self,
        input: &Path,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String> {
        let (dependencies, main) = resolve_packages(input)?;
        let mut files = vec![main.clone()];
        files.extend(dependencies);
        if let Some(certificate) = find_certificate(input, &main) {
            files.push(certificate);
        }
        self.install_packages(&files, progress)
    }

    fn upload_file(
        &self,
        local: &Path,
        remote_path: &str,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String> {
        if !local.is_file() {
            return Err(format!("{} is not a file.", local.display()));
        }
        let package = self.installed_package(&self.config.package_family)?;
        let sub_path = local_state_sub_path(remote_path);
        let boundary = multipart_boundary();
        let files = [local.to_path_buf()];
        let (stream, total) = multipart_files_stream(&boundary, &files)?;
        let url = file_upload_url(&self.config.base_url(), &sub_path, &package.full_name);
        let counting = Counting {
            inner: Box::new(stream),
            total,
            sent: 0,
            last_percent: 0,
            report: progress,
        };
        self.done(
            self.request("POST", &url)
                .set(
                    "Content-Type",
                    &format!("multipart/form-data; boundary={boundary}"),
                )
                .set("Content-Length", &total.to_string())
                .send(counting),
        )?;
        Ok(())
    }

    fn upload_tree(
        &self,
        local_dir: &Path,
        remote_dir: &str,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String> {
        if !local_dir.is_dir() {
            return Err(format!("{} is not a folder.", local_dir.display()));
        }
        let mut files: Vec<(String, PathBuf)> = Vec::new();
        let mut ignored: Vec<String> = Vec::new();
        walk_assets(local_dir, local_dir, &mut files, &mut ignored)?;
        let total: u64 = files
            .iter()
            .map(|(_, p)| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
            .sum();
        let mut sent = 0u64;
        // The portal creates the folders from each upload's path, so files go
        // up directly under their relative paths; progress accumulates across
        // the whole tree. Empty folders carry no files and are skipped.
        let _ = &ignored;
        for (rel, path) in &files {
            let remote = format!("{}/{rel}", remote_dir.trim_end_matches('/'));
            let before = sent;
            self.upload_file(path, &remote, &mut |p: Progress| {
                progress(Progress::new(before + p.sent.min(p.total), total));
            })?;
            sent += fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        }
        Ok(())
    }

    fn launch_app(&self, package_family: &str) -> Result<(), String> {
        let package = self.installed_package(package_family)?;
        let app_id = if package.app_id.is_empty() {
            "App"
        } else {
            &package.app_id
        };
        let aumid = format!("{}!{}", package.family, app_id);
        let body = format!(
            "appid={}&package={}",
            url_encode(&hex64_encode(&aumid)),
            url_encode(&hex64_encode(&package.full_name))
        );
        let url = launch_app_url(&self.config.base_url());
        self.done(
            self.request("POST", &url)
                .set("Content-Type", "application/x-www-form-urlencoded")
                .set("Content-Length", &body.len().to_string())
                .send(io::Cursor::new(body.into_bytes())),
        )?;
        Ok(())
    }
}

/// The ureq agent for this client only. The Device Portal serves a self-signed
/// certificate for the console's IP, so chain and host checks it cannot pass are
/// skipped *here* (a console the player typed in, on their own network, behind
/// Basic auth); handshake signatures still go through rustls' own verifier, so a
/// reply still has to be signed by the key in the certificate presented.
fn portal_agent() -> ureq::Agent {
    use ureq::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use ureq::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use ureq::rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore};

    #[derive(Debug)]
    struct PortalVerifier {
        signatures: Arc<ureq::rustls::client::WebPkiServerVerifier>,
    }

    impl ServerCertVerifier for PortalVerifier {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, TlsError> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            self.signatures.verify_tls12_signature(message, cert, dss)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            self.signatures.verify_tls13_signature(message, cert, dss)
        }

        fn supported_verify_schemes(&self) -> Vec<ureq::rustls::SignatureScheme> {
            self.signatures.supported_verify_schemes()
        }
    }

    let provider = Arc::new(ureq::rustls::crypto::ring::default_provider());
    let signatures = ureq::rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(RootCertStore::empty()),
        provider.clone(),
    )
    .build()
    .expect("the empty-roots signature verifier builds");
    let tls = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&ureq::rustls::version::TLS12, &ureq::rustls::version::TLS13])
        .expect("TLS 1.2 and 1.3 are supported")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PortalVerifier { signatures }))
        .with_no_client_auth();
    ureq::AgentBuilder::new()
        .user_agent(&format!("horizon-launcher/{}", crate::backend::VERSION))
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .timeout_write(Duration::from_secs(600))
        .tls_config(Arc::new(tls))
        .build()
}

// ---------------------------------------------------------------------------
// The wizard's state (item 57's logic; `xbox_page.rs` draws it).

/// The wizard's four checks, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WizardStep {
    /// The Xbox answers on its Device Portal.
    Connection,
    /// The `.msix`/`.appx` (and its VCLibs dependency) installs.
    InstallPackage,
    /// The assets tree lands extracted in the app's `LocalState/horizon-26.3`.
    SendAssets,
    /// Done: open the game on the console.
    Done,
}

impl WizardStep {
    pub const ALL: [WizardStep; 4] = [
        WizardStep::Connection,
        WizardStep::InstallPackage,
        WizardStep::SendAssets,
        WizardStep::Done,
    ];

    pub fn index(self) -> usize {
        match self {
            WizardStep::Connection => 0,
            WizardStep::InstallPackage => 1,
            WizardStep::SendAssets => 2,
            WizardStep::Done => 3,
        }
    }

    pub fn next(self) -> Option<WizardStep> {
        WizardStep::ALL.get(self.index() + 1).copied()
    }

    pub fn previous(self) -> Option<WizardStep> {
        self.index().checked_sub(1).map(|i| WizardStep::ALL[i])
    }
}

/// One check's outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepStatus {
    Pending,
    Running,
    Done,
    Failed(String),
}

/// The wizard's whole state: where things are, what each check did, and the last
/// thing worth saying. The page reads it; [`WizardState::run_current`] drives it.
#[derive(Clone, Debug)]
pub struct WizardState {
    pub config: XdpConfig,
    /// The package file, or the folder holding the package and its VCLibs.
    pub package_input: PathBuf,
    /// The prepared resources folder, sent extracted to `LocalState/horizon-26.3`.
    pub assets_dir: PathBuf,
    pub step: WizardStep,
    pub statuses: [StepStatus; 4],
    /// Percentage of the current step's transfer, from its progress reports.
    pub percent: u8,
    /// The last outcome, in the words the step produced (shown through `tr`).
    pub message: String,
    /// The console's answer at the first check.
    pub device: Option<DeviceInfo>,
}

impl WizardState {
    pub fn new(config: XdpConfig, package_input: PathBuf, assets_dir: PathBuf) -> Self {
        Self {
            config,
            package_input,
            assets_dir,
            step: WizardStep::Connection,
            statuses: [
                StepStatus::Pending,
                StepStatus::Pending,
                StepStatus::Pending,
                StepStatus::Pending,
            ],
            percent: 0,
            message: String::new(),
            device: None,
        }
    }

    pub fn current_status(&self) -> &StepStatus {
        &self.statuses[self.step.index()]
    }

    pub fn is_current_done(&self) -> bool {
        matches!(self.current_status(), StepStatus::Done)
    }

    pub fn is_running(&self) -> bool {
        matches!(self.current_status(), StepStatus::Running)
    }

    /// Move to the next check, only from a finished one.
    pub fn advance(&mut self) -> bool {
        if !self.is_current_done() {
            return false;
        }
        match self.step.next() {
            Some(next) => {
                self.step = next;
                self.percent = 0;
                self.message.clear();
                true
            }
            None => false,
        }
    }

    /// Go back to re-run an earlier check (its outcome is forgotten).
    pub fn back(&mut self) -> bool {
        if self.is_running() {
            return false;
        }
        match self.step.previous() {
            Some(previous) => {
                self.step = previous;
                self.statuses[previous.index()] = StepStatus::Pending;
                self.percent = 0;
                self.message.clear();
                true
            }
            None => false,
        }
    }

    pub fn apply_progress(&mut self, progress: Progress) {
        self.percent = progress.percent();
        if matches!(self.current_status(), StepStatus::Pending | StepStatus::Failed(_)) {
            self.statuses[self.step.index()] = StepStatus::Running;
        }
    }

    pub fn mark_running(&mut self) {
        self.statuses[self.step.index()] = StepStatus::Running;
        self.percent = 0;
        self.message.clear();
    }

    pub fn finish_ok(&mut self, message: impl Into<String>) {
        self.statuses[self.step.index()] = StepStatus::Done;
        self.percent = 100;
        self.message = message.into();
    }

    pub fn finish_err(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.statuses[self.step.index()] = StepStatus::Failed(message.clone());
        self.message = message;
    }

    /// Runs the current check against `portal` (blocking; the page runs it off the
    /// UI thread). Progress lands in `percent` as it goes.
    pub fn run_current(&mut self, portal: &dyn XboxPortal) -> Result<(), String> {
        self.run_current_with(portal, &mut |_: Progress| {})
    }

    /// [`WizardState::run_current`] with every progress report also handed to
    /// `report` (the page sends it to the UI thread over a channel).
    pub fn run_current_with(
        &mut self,
        portal: &dyn XboxPortal,
        report: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), String> {
        self.mark_running();
        let result = self.run_step(portal, report);
        match &result {
            Ok(message) => {
                self.finish_ok(message.clone());
                Ok(())
            }
            Err(error) => {
                self.finish_err(error.clone());
                Err(error.clone())
            }
        }
    }

    fn run_step(
        &mut self,
        portal: &dyn XboxPortal,
        report: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<String, String> {
        match self.step {
            WizardStep::Connection => {
                let info = portal.reachable()?;
                let said = match &info.name {
                    Some(name) => format!("Xbox: {name}"),
                    None => "The Xbox answered.".into(),
                };
                self.device = Some(info);
                Ok(said)
            }
            WizardStep::InstallPackage => {
                let input = self.package_input.clone();
                portal.install_package_folder(&input, &mut |p: Progress| {
                    self.apply_progress(p);
                    report(p);
                })?;
                Ok("Installed".into())
            }
            WizardStep::SendAssets => {
                // The game looks for `<LocalFolder>/horizon-26.3` (see
                // resolve_resources_dir in the client) and the portal cannot
                // unzip an archive on the console, so the tree goes up
                // extracted, file by file - a lone assets.zip in LocalState
                // would never be seen.
                let remote = local_state_path(&self.config.package_family, RESOURCES_DIR_NAME)?;
                let assets_dir = self.assets_dir.clone();
                portal.upload_tree(&assets_dir, &remote, &mut |p: Progress| {
                    self.apply_progress(p);
                    report(p);
                })?;
                Ok("Sent the game files to the Xbox.".into())
            }
            WizardStep::Done => {
                portal.launch_app(&self.config.package_family)?;
                Ok("The game was opened on the Xbox.".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "horizon-launcher-xbox-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn put(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn zip_assets_roots_the_archive_at_the_folders_content() {
        let root = scratch("zip");
        put(&root.join("assets/a.txt"), b"hello");
        put(&root.join("assets/sub/b.bin"), &[0, 1, 2, 3]);
        fs::create_dir_all(root.join("assets/empty")).unwrap();
        let zip_path = root.join("out/assets.zip");
        let report = zip_assets(&root.join("assets"), &zip_path).unwrap();
        assert_eq!(report.entries, 2);
        assert_eq!(report.uncompressed_bytes, 9);
        assert!(report.compressed_bytes > 0);
        let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
        let mut names: Vec<String> = archive
            .file_names()
            .map(|n| n.unwrap().to_string())
            .collect();
        names.sort();
        // No wrapping "assets/" folder: the root is the folder's content.
        assert_eq!(names, vec!["a.txt", "empty/", "sub/b.bin"]);
        let mut got = Vec::new();
        archive.by_name("sub/b.bin").unwrap().read_to_end(&mut got).unwrap();
        assert_eq!(got, vec![0, 1, 2, 3]);
    }

    #[test]
    fn zip_assets_refuses_a_missing_folder() {
        let root = scratch("zip-missing");
        assert!(zip_assets(&root.join("nope"), &root.join("x.zip")).is_err());
    }

    #[test]
    fn url_builders_carry_host_port_and_encoded_paths() {
        let config = XdpConfig::new("192.168.1.20", "user", "pass", "Family_1");
        assert_eq!(config.base_url(), "https://192.168.1.20:11443");
        assert_eq!(
            device_info_url(&config.base_url()),
            "https://192.168.1.20:11443/api/os/deviceinfo"
        );
        assert_eq!(
            package_install_url(&config.base_url(), "Horizon UWP.msix"),
            "https://192.168.1.20:11443/api/app/packagemanager/package?package=Horizon%20UWP.msix"
        );
        assert_eq!(
            packages_url(&config.base_url()),
            "https://192.168.1.20:11443/api/app/packagemanager/packages"
        );
        assert_eq!(
            file_upload_url(
                &config.base_url(),
                "/LocalState/horizon-26.3/a b",
                "HorizonUWP_0.1.0.0_x64_Test"
            ),
            "https://192.168.1.20:11443/api/filesystem/apps/file?knownfolderid=LocalAppData&path=%2FLocalState%2Fhorizon-26.3%2Fa%20b&packagefullname=HorizonUWP_0.1.0.0_x64_Test"
        );
        assert_eq!(
            launch_app_url(&config.base_url()),
            "https://192.168.1.20:11443/api/taskmanager/app"
        );
        assert_eq!(
            local_state_sub_path("LocalAppData/Family_1/LocalState/horizon-26.3/assets/a.txt"),
            "/LocalState/horizon-26.3/assets"
        );
        assert_eq!(
            local_state_sub_path("LocalAppData/Family_1/LocalState/a.txt"),
            "/LocalState"
        );
        assert_eq!(hex64_encode("App"), "QXBw");
        // A host typed with scheme or port loses both; a bare IPv6 stays whole.
        assert_eq!(normalize_host("https://10.0.0.2:11443/"), "10.0.0.2");
        assert_eq!(normalize_host("fe80::1"), "fe80::1");
        assert_eq!(XdpConfig::new("fe80::1", "u", "p", "F").base_url(), "https://[fe80::1]:11443");
        assert_eq!(basic_auth_header("user", "pass"), "Basic dXNlcjpwYXNz");
    }

    #[test]
    fn local_state_paths_stay_inside_localstate() {
        assert_eq!(
            local_state_path("Family_1", "assets.zip").unwrap(),
            "LocalAppData/Family_1/LocalState/assets.zip"
        );
        assert_eq!(
            local_state_path("Family_1", "\\sub\\a.txt").unwrap(),
            "LocalAppData/Family_1/LocalState/sub/a.txt"
        );
        assert_eq!(
            local_state_path("Family_1", "").unwrap(),
            "LocalAppData/Family_1/LocalState"
        );
        assert!(local_state_path("Family_1", "../escape").is_err());
        assert!(local_state_path("", "assets.zip").is_err());
    }

    #[test]
    fn percentages_clamp_and_empty_bodies_read_zero() {
        assert_eq!(percent_of(0, 100), 0);
        assert_eq!(percent_of(1, 4), 25);
        assert_eq!(percent_of(150, 100), 100);
        assert_eq!(percent_of(10, 0), 0);
        assert_eq!(Progress::new(3, 8).percent(), 37);
    }

    #[test]
    fn multipart_stream_matches_the_pure_builder() {
        let root = scratch("multipart");
        put(&root.join("pkg.appx"), b"package-bytes");
        let boundary = "test-boundary";
        let (mut stream, total) =
            multipart_files_stream(boundary, &[root.join("pkg.appx")]).unwrap();
        let mut streamed = Vec::new();
        stream.read_to_end(&mut streamed).unwrap();
        assert_eq!(streamed.len() as u64, total);
        let pure = build_multipart(
            boundary,
            &[MultipartPart::File {
                field: "pkg.appx",
                filename: "pkg.appx",
                content_type: "application/octet-stream",
                data: b"package-bytes",
            }],
        );
        assert_eq!(streamed, pure);
        assert_eq!(multipart_escape("a\"b\r\nc"), "a_b__c");
    }

    #[test]
    fn progress_reader_reports_through_the_upload() {
        let root = scratch("progress");
        put(&root.join("data.bin"), &vec![7u8; 1000]);
        let (stream, total) =
            multipart_files_stream("b", &[root.join("data.bin")]).unwrap();
        let seen: Arc<Mutex<Vec<Progress>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let mut counting = Counting {
            inner: Box::new(stream),
            total,
            sent: 0,
            last_percent: 0,
            report: &mut move |p: Progress| sink.lock().unwrap().push(p),
        };
        let mut all = Vec::new();
        counting.read_to_end(&mut all).unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(all.len() as u64, total);
        assert!(!seen.is_empty());
        assert_eq!(seen.last().unwrap().sent, total);
        assert_eq!(seen.last().unwrap().percent(), 100);
        assert!(seen.windows(2).all(|w| w[0].percent() <= w[1].percent()));
    }

    #[test]
    fn vclibs_installs_before_the_main_package() {
        let root = scratch("packages");
        put(&root.join("Microsoft.VCLibs.x64.14.appx"), b"dep");
        put(&root.join("Horizon.msix"), b"main");
        put(&root.join("notes.txt"), b"no");
        let (dependencies, main) = resolve_packages(&root).unwrap();
        assert_eq!(main.file_name().unwrap(), "Horizon.msix");
        assert_eq!(dependencies.len(), 1);
        assert!(dependencies[0].file_name().unwrap().to_string_lossy().contains("VCLibs"));
        // A package file resolves its own siblings the same way.
        let (deps2, main2) = resolve_packages(&root.join("Horizon.msix")).unwrap();
        assert_eq!(main2, root.join("Horizon.msix"));
        assert_eq!(deps2, dependencies);
        assert!(is_dependency_package(&root.join("microsoft.vclibs.arm64.appx")));
        assert!(!is_dependency_package(&root.join("Horizon.appx")));
    }

    #[test]
    fn device_info_and_install_state_read_the_portals_spellings() {
        let info = parse_device_info(&serde_json::json!({
            "DeviceName": "Living room Xbox", "PlatformName": "XboxSeriesX", "OSVersion": "10.0.1"
        }));
        assert_eq!(info.name.as_deref(), Some("Living room Xbox"));
        assert_eq!(info.platform.as_deref(), Some("XboxSeriesX"));
        assert_eq!(info.os_version.as_deref(), Some("10.0.1"));
        assert_eq!(
            install_state_status(&serde_json::json!({"State": "Completed"})),
            InstallState::Done
        );
        assert_eq!(
            install_state_status(&serde_json::json!({"status": "installing", "Progress": 42})),
            InstallState::Running(Some(42))
        );
        assert!(matches!(
            install_state_status(&serde_json::json!({"State": "Failed", "CodeText": "bad package"})),
            InstallState::Failed(m) if m == "bad package"
        ));
        assert_eq!(
            install_state_status(&serde_json::json!({"Code": 0, "CodeText": "ok", "Success": true})),
            InstallState::Done
        );
        assert!(matches!(
            install_state_status(&serde_json::json!({"Code": 26, "CodeText": "bad package", "Reason": "nope", "Success": false})),
            InstallState::Failed(m) if m == "bad package"
        ));
        let installed = parse_installed_packages(&serde_json::json!({
            "InstalledPackages": [{
                "Name": "HorizonUWP",
                "PackageFullName": "HorizonUWP_0.1.0.0_x64_Test",
                "PackageFamilyName": "HorizonUWP_test",
                "PackageRelativeId": "App"
            }]
        }));
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].full_name, "HorizonUWP_0.1.0.0_x64_Test");
        assert_eq!(installed[0].family, "HorizonUWP_test");
        assert_eq!(installed[0].app_id, "App");
        assert_eq!(
            install_state_status(&serde_json::json!({"other": 1})),
            InstallState::Unknown
        );
    }

    /// A portal that records what it was asked, in the wizard's order.
    struct FakePortal {
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl XboxPortal for FakePortal {
        fn reachable(&self) -> Result<DeviceInfo, String> {
            self.calls.lock().unwrap().push("reachable".into());
            Ok(DeviceInfo {
                name: Some("Fake Xbox".into()),
                platform: Some("Xbox".into()),
                os_version: None,
            })
        }

        fn install_package(
            &self,
            package: &Path,
            progress: &mut (dyn FnMut(Progress) + Send),
        ) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!(
                "install:{}",
                package.file_name().unwrap().to_string_lossy()
            ));
            progress(Progress::new(1, 2));
            progress(Progress::new(2, 2));
            Ok(())
        }

        fn upload_file(
            &self,
            _local: &Path,
            remote_path: &str,
            progress: &mut (dyn FnMut(Progress) + Send),
        ) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("upload:{remote_path}"));
            progress(Progress::new(1, 1));
            Ok(())
        }

        fn upload_tree(
            &self,
            _: &Path,
            remote_dir: &str,
            progress: &mut (dyn FnMut(Progress) + Send),
        ) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("upload_tree:{remote_dir}"));
            progress(Progress::new(1, 1));
            Ok(())
        }

        fn launch_app(&self, package_family: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("launch:{package_family}"));
            Ok(())
        }
    }

    #[test]
    fn the_wizard_walks_all_four_checks_in_order() {
        let root = scratch("wizard");
        put(&root.join("pkg/Microsoft.VCLibs.x64.appx"), b"dep");
        put(&root.join("pkg/Horizon.msix"), b"main");
        put(&root.join("assets/a.txt"), b"hello");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let portal = FakePortal {
            calls: Arc::clone(&calls),
        };
        let mut wizard = WizardState::new(
            XdpConfig::new("192.168.1.20", "u", "p", "Family_1"),
            root.join("pkg"),
            root.join("assets"),
        );
        // Next is refused until the current check is done.
        assert!(!wizard.advance());
        for step in WizardStep::ALL {
            assert_eq!(wizard.step, step);
            wizard.run_current(&portal).unwrap();
            assert!(wizard.is_current_done(), "{step:?} finished");
            assert_eq!(wizard.percent, 100);
            wizard.advance();
        }
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "reachable".to_string(),
                "install:Microsoft.VCLibs.x64.appx".to_string(),
                "install:Horizon.msix".to_string(),
                "upload_tree:LocalAppData/Family_1/LocalState/horizon-26.3".to_string(),
                "launch:Family_1".to_string(),
            ]
        );
        assert_eq!(wizard.device.unwrap().name.as_deref(), Some("Fake Xbox"));
    }

    #[test]
    fn the_wizard_remembers_a_failed_check() {
        struct Failing;
        impl XboxPortal for Failing {
            fn reachable(&self) -> Result<DeviceInfo, String> {
                Err("No connection to the Xbox at 192.168.1.20: timed out".into())
            }
            fn install_package(&self, _: &Path, _: &mut (dyn FnMut(Progress) + Send)) -> Result<(), String> {
                Ok(())
            }
            fn upload_file(&self, _: &Path, _: &str, _: &mut (dyn FnMut(Progress) + Send)) -> Result<(), String> {
                Ok(())
            }
            fn upload_tree(&self, _: &Path, _: &str, _: &mut (dyn FnMut(Progress) + Send)) -> Result<(), String> {
                Ok(())
            }
            fn launch_app(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }
        let root = scratch("wizard-fail");
        let mut wizard = WizardState::new(
            XdpConfig::new("192.168.1.20", "u", "p", "Family_1"),
            root.clone(),
            root,
        );
        assert!(wizard.run_current(&Failing).is_err());
        assert!(matches!(wizard.current_status(), StepStatus::Failed(_)));
        assert!(!wizard.advance());
    }
}
