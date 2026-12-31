//! Verified GitHub release self-update: version comparison, digest checks, bounded tar.gz extraction and HTTPS transport.

use flate2::read::GzDecoder;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fmt, io::Read, time::Duration};

const RELEASE_API_URL: &str = "https://api.github.com/repos/seyallius/arise/releases/latest";
const RELEASE_ASSET: &str = "arise-linux-x86_64.tar.gz";
const EXECUTABLE_ENTRY: &str = "arise-linux-x86_64/arise";
const API_ACCEPT: &str = "application/vnd.github+json";
const ASSET_ACCEPT: &str = "application/octet-stream";
const TRUSTED_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];
const MAX_RELEASE_JSON: usize = 4 * 1024 * 1024;
const MAX_COMPRESSED: usize = 32 * 1024 * 1024;
const MAX_BINARY: usize = 32 * 1024 * 1024;
const MAX_EXTRACTED: usize = 64 * 1024 * 1024;
const TAR_BLOCK: usize = 512;
const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Sanitized update failure. Every message is a static string with no URLs, responses or digests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateError(&'static str);

impl UpdateError {
    const fn new(message: &'static str) -> Self {
        Self(message)
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for UpdateError {}

/// One bounded HTTPS GET response returned by a testable transport seam.
#[derive(Debug)]
pub struct FetchResponse {
    pub bytes: Vec<u8>,
    pub final_url: String,
}

pub trait Fetcher {
    async fn get(
        &self,
        url: &str,
        accept: &str,
        max_bytes: usize,
    ) -> Result<FetchResponse, UpdateError>;
}

pub struct HttpFetcher {
    client: reqwest::Client,
    user_agent: String,
}

impl HttpFetcher {
    pub fn new() -> Result<Self, UpdateError> {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    attempt.error("too many redirects")
                } else if validate_trusted_url(attempt.url().as_str()).is_ok() {
                    attempt.follow()
                } else {
                    attempt.error("untrusted redirect")
                }
            }))
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|_| UpdateError::new("cannot build HTTP client"))?;
        Ok(Self {
            client,
            user_agent: format!("arise/{}", env!("CARGO_PKG_VERSION")),
        })
    }
}

impl Fetcher for HttpFetcher {
    async fn get(
        &self,
        url: &str,
        accept: &str,
        max_bytes: usize,
    ) -> Result<FetchResponse, UpdateError> {
        validate_trusted_url(url)?;
        let mut response = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, accept)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|_| UpdateError::new("GitHub request failed"))?;
        validate_trusted_url(response.url().as_str())?;
        if !response.status().is_success() {
            return Err(UpdateError::new("GitHub request failed"));
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(UpdateError::new("release response exceeds size limit"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| UpdateError::new("could not read GitHub response"))?
        {
            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                return Err(UpdateError::new("release response exceeds size limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(FetchResponse {
            final_url: response.url().to_string(),
            bytes,
        })
    }
}

fn validate_trusted_url(raw: &str) -> Result<(), UpdateError> {
    let url = reqwest::Url::parse(raw).map_err(|_| UpdateError::new("release URL is invalid"))?;
    let host = url
        .host_str()
        .ok_or_else(|| UpdateError::new("release URL is not a trusted GitHub HTTPS URL"))?;
    let port_ok = url.port().is_none_or(|port| port == 443);
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || !port_ok
        || !TRUSTED_HOSTS
            .iter()
            .any(|trusted| host.eq_ignore_ascii_case(trusted))
    {
        return Err(UpdateError::new(
            "release URL is not a trusted GitHub HTTPS URL",
        ));
    }
    Ok(())
}

async fn fetch_validated<F: Fetcher>(
    fetcher: &F,
    url: &str,
    accept: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, UpdateError> {
    validate_trusted_url(url)?;
    let response = fetcher.get(url, accept, max_bytes).await?;
    validate_trusted_url(&response.final_url)?;
    if response.bytes.len() > max_bytes {
        return Err(UpdateError::new("release response exceeds size limit"));
    }
    Ok(response.bytes)
}

#[derive(Deserialize)]
struct TagResponse {
    tag_name: String,
}

#[derive(Deserialize)]
struct ReleaseResponse {
    tag_name: String,
    #[serde(default)]
    assets: Vec<AssetResponse>,
}

#[derive(Deserialize)]
struct AssetResponse {
    name: String,
    #[serde(default)]
    browser_download_url: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug)]
struct Release {
    version: Version,
    asset_url: String,
    digest: String,
}

#[derive(Debug)]
pub enum Prepared {
    UpToDate,
    Ready { version: Version, binary: Vec<u8> },
}

pub fn current_version() -> Result<Version, UpdateError> {
    Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|_| UpdateError::new("current arise version is invalid"))
}

fn parse_tag(tag: &str) -> Result<Version, UpdateError> {
    let raw = tag.strip_prefix('v').unwrap_or(tag);
    Version::parse(raw).map_err(|_| UpdateError::new("release tag is not valid semver"))
}

fn parse_digest(raw: &str) -> Result<String, UpdateError> {
    let hex = raw
        .strip_prefix("sha256:")
        .ok_or_else(|| UpdateError::new("release asset digest is missing or malformed"))?;
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(UpdateError::new(
            "release asset digest is missing or malformed",
        ));
    }
    Ok(hex.to_ascii_lowercase())
}

fn parse_release_response(bytes: &[u8]) -> Result<ReleaseResponse, UpdateError> {
    serde_json::from_slice(bytes).map_err(|_| UpdateError::new("invalid release metadata"))
}

fn release_asset(response: ReleaseResponse, version: Version) -> Result<Release, UpdateError> {
    let mut matching = response
        .assets
        .into_iter()
        .filter(|asset| asset.name == RELEASE_ASSET);
    let asset = matching
        .next()
        .ok_or_else(|| UpdateError::new("release does not provide arise-linux-x86_64.tar.gz"))?;
    if matching.next().is_some() {
        return Err(UpdateError::new(
            "release contains duplicate arise-linux-x86_64.tar.gz assets",
        ));
    }
    let asset_url = asset
        .browser_download_url
        .filter(|url| !url.is_empty())
        .or_else(|| asset.url.filter(|url| !url.is_empty()))
        .ok_or_else(|| UpdateError::new("release asset has no download URL"))?;
    validate_trusted_url(&asset_url)?;
    let digest = parse_digest(
        asset
            .digest
            .as_deref()
            .ok_or_else(|| UpdateError::new("release asset digest is missing or malformed"))?,
    )?;
    Ok(Release {
        version,
        asset_url,
        digest,
    })
}

#[cfg(test)]
fn parse_release(bytes: &[u8]) -> Result<Release, UpdateError> {
    let response = parse_release_response(bytes)?;
    let version = parse_tag(&response.tag_name)?;
    release_asset(response, version)
}

pub async fn latest_version<F: Fetcher>(fetcher: &F) -> Result<Version, UpdateError> {
    let bytes = fetch_validated(fetcher, RELEASE_API_URL, API_ACCEPT, MAX_RELEASE_JSON).await?;
    let response: TagResponse =
        serde_json::from_slice(&bytes).map_err(|_| UpdateError::new("invalid release metadata"))?;
    parse_tag(&response.tag_name)
}

pub async fn prepare_update<F: Fetcher>(
    fetcher: &F,
    current: &Version,
) -> Result<Prepared, UpdateError> {
    let bytes = fetch_validated(fetcher, RELEASE_API_URL, API_ACCEPT, MAX_RELEASE_JSON).await?;
    let response = parse_release_response(&bytes)?;
    let version = parse_tag(&response.tag_name)?;
    if version <= *current {
        return Ok(Prepared::UpToDate);
    }
    let release = release_asset(response, version)?;
    let archive =
        fetch_validated(fetcher, &release.asset_url, ASSET_ACCEPT, MAX_COMPRESSED).await?;
    verify_digest(&archive, &release.digest)?;
    let binary = extract_executable(&archive)?;
    Ok(Prepared::Ready {
        version: release.version,
        binary,
    })
}

fn verify_digest(bytes: &[u8], expected: &str) -> Result<(), UpdateError> {
    let digest = Sha256::digest(bytes);
    let mut actual = String::with_capacity(64);
    for byte in digest {
        use fmt::Write as _;
        let _ = write!(actual, "{byte:02x}");
    }
    if actual != expected {
        return Err(UpdateError::new(
            "release asset SHA-256 digest does not match",
        ));
    }
    Ok(())
}

pub fn extract_executable(archive: &[u8]) -> Result<Vec<u8>, UpdateError> {
    if archive.len() > MAX_COMPRESSED {
        return Err(UpdateError::new("release archive exceeds 32 MiB"));
    }
    let malformed = || UpdateError::new("release archive is malformed");
    let mut decoder = GzDecoder::new(archive);
    let mut total = 0usize;
    let mut header = [0u8; TAR_BLOCK];
    let mut found = None;
    let mut seen_target = false;
    loop {
        if !read_header(&mut decoder, &mut header, &mut total)? {
            break;
        }
        if header.iter().all(|&byte| byte == 0) {
            drain_end(&mut decoder, &mut total)?;
            break;
        }
        validate_tar_header(&header)?;
        let name = tar_path(&header)?;
        let size = parse_tar_number(&header[124..136])?;
        let size = usize::try_from(size).map_err(|_| malformed())?;
        let typeflag = header[156];
        let padded = size
            .checked_add(TAR_BLOCK - 1)
            .and_then(|rounded| rounded.checked_div(TAR_BLOCK))
            .and_then(|blocks| blocks.checked_mul(TAR_BLOCK))
            .ok_or_else(malformed)?;
        let needed = TAR_BLOCK.checked_add(padded).ok_or_else(malformed)?;
        if total
            .checked_add(needed)
            .is_none_or(|end| end > MAX_EXTRACTED)
        {
            return Err(UpdateError::new("release archive expansion exceeds limit"));
        }
        if name == EXECUTABLE_ENTRY {
            if seen_target {
                return Err(UpdateError::new(
                    "release archive contains duplicate executable entries",
                ));
            }
            seen_target = true;
            if !matches!(typeflag, b'0' | 0) {
                return Err(UpdateError::new(
                    "release archive executable entry is not a regular file",
                ));
            }
            if size > MAX_BINARY {
                return Err(UpdateError::new("release executable exceeds 32 MiB"));
            }
            let mut binary = vec![0u8; size];
            read_exact_counted(&mut decoder, &mut binary, &mut total)?;
            skip_counted(&mut decoder, padded - size, &mut total)?;
            if binary.is_empty() {
                return Err(UpdateError::new("release executable is empty"));
            }
            found = Some(binary);
        } else {
            match typeflag {
                b'0' | 0 => {}
                b'5' if size == 0 => {}
                b'5' => return Err(malformed()),
                _ => {
                    return Err(UpdateError::new(
                        "release archive contains an unsupported entry",
                    ))
                }
            }
            skip_counted(&mut decoder, size, &mut total)?;
            skip_counted(&mut decoder, padded - size, &mut total)?;
        }
    }
    found.ok_or_else(|| UpdateError::new("release archive is missing arise-linux-x86_64/arise"))
}

fn read_header(
    reader: &mut impl Read,
    header: &mut [u8; TAR_BLOCK],
    total: &mut usize,
) -> Result<bool, UpdateError> {
    let mut filled = 0;
    while filled < TAR_BLOCK {
        let count = reader
            .read(&mut header[filled..])
            .map_err(|_| UpdateError::new("release archive is malformed"))?;
        if count == 0 {
            if filled == 0 {
                return Ok(false);
            }
            return Err(UpdateError::new("release archive is malformed"));
        }
        filled += count;
        *total = total
            .checked_add(count)
            .ok_or_else(|| UpdateError::new("release archive expansion exceeds limit"))?;
        if *total > MAX_EXTRACTED {
            return Err(UpdateError::new("release archive expansion exceeds limit"));
        }
    }
    Ok(true)
}

fn read_exact_counted(
    reader: &mut impl Read,
    buffer: &mut [u8],
    total: &mut usize,
) -> Result<(), UpdateError> {
    let mut offset = 0;
    while offset < buffer.len() {
        let count = reader
            .read(&mut buffer[offset..])
            .map_err(|_| UpdateError::new("release archive is malformed"))?;
        if count == 0 {
            return Err(UpdateError::new("release archive is malformed"));
        }
        offset += count;
        *total = total
            .checked_add(count)
            .ok_or_else(|| UpdateError::new("release archive expansion exceeds limit"))?;
        if *total > MAX_EXTRACTED {
            return Err(UpdateError::new("release archive expansion exceeds limit"));
        }
    }
    Ok(())
}

fn skip_counted(
    reader: &mut impl Read,
    mut length: usize,
    total: &mut usize,
) -> Result<(), UpdateError> {
    let mut buffer = [0u8; 8192];
    while length > 0 {
        let limit = length.min(buffer.len());
        let count = reader
            .read(&mut buffer[..limit])
            .map_err(|_| UpdateError::new("release archive is malformed"))?;
        if count == 0 {
            return Err(UpdateError::new("release archive is malformed"));
        }
        length -= count;
        *total = total
            .checked_add(count)
            .ok_or_else(|| UpdateError::new("release archive expansion exceeds limit"))?;
        if *total > MAX_EXTRACTED {
            return Err(UpdateError::new("release archive expansion exceeds limit"));
        }
    }
    Ok(())
}

fn drain_end(reader: &mut impl Read, total: &mut usize) -> Result<(), UpdateError> {
    let mut buffer = [0u8; 8192];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|_| UpdateError::new("release archive is malformed"))?;
        if count == 0 {
            return Ok(());
        }
        if buffer[..count].iter().any(|&byte| byte != 0) {
            return Err(UpdateError::new("release archive has trailing data"));
        }
        *total = total
            .checked_add(count)
            .ok_or_else(|| UpdateError::new("release archive expansion exceeds limit"))?;
        if *total > MAX_EXTRACTED {
            return Err(UpdateError::new("release archive expansion exceeds limit"));
        }
    }
}

fn validate_tar_header(header: &[u8; TAR_BLOCK]) -> Result<(), UpdateError> {
    let expected = parse_tar_number(&header[148..156])?;
    let sum: u64 = header
        .iter()
        .enumerate()
        .map(|(index, &byte)| {
            if (148..156).contains(&index) {
                u64::from(b' ')
            } else {
                u64::from(byte)
            }
        })
        .sum();
    if sum != expected {
        return Err(UpdateError::new("release archive is malformed"));
    }
    let magic = &header[257..263];
    if !magic.starts_with(b"ustar") && magic.iter().any(|&byte| byte != 0) {
        return Err(UpdateError::new("release archive is malformed"));
    }
    Ok(())
}

fn parse_tar_number(field: &[u8]) -> Result<u64, UpdateError> {
    let mut end = field.len();
    while end > 0 && matches!(field[end - 1], 0 | b' ') {
        end -= 1;
    }
    let mut start = 0;
    while start < end && field[start] == b' ' {
        start += 1;
    }
    if start == end {
        return Ok(0);
    }
    let mut value = 0u64;
    for &byte in &field[start..end] {
        if !(b'0'..=b'7').contains(&byte) {
            return Err(UpdateError::new("release archive is malformed"));
        }
        value = value
            .checked_mul(8)
            .and_then(|current| current.checked_add(u64::from(byte - b'0')))
            .ok_or_else(|| UpdateError::new("release archive is malformed"))?;
    }
    Ok(value)
}

fn c_string(bytes: &[u8]) -> Result<&str, UpdateError> {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).map_err(|_| UpdateError::new("release archive is malformed"))
}

fn tar_path(header: &[u8; TAR_BLOCK]) -> Result<String, UpdateError> {
    let name = c_string(&header[0..100])?;
    let magic = &header[257..263];
    let prefix = if magic.starts_with(b"ustar") {
        c_string(&header[345..500])?
    } else {
        ""
    };
    let path = if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    };
    if path.is_empty() || path.starts_with('/') || path.split('/').any(|part| part == "..") {
        return Err(UpdateError::new("release archive is malformed"));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use serde_json::json;
    use std::{collections::VecDeque, io::Write, sync::Mutex};

    const API_URL: &str = "https://api.github.com/repos/seyallius/arise/releases/latest";
    const ASSET_URL: &str =
        "https://github.com/seyallius/arise/releases/download/v0.3.0/arise-linux-x86_64.tar.gz";
    const FINAL_ASSET_URL: &str =
        "https://release-assets.githubusercontent.com/github-production-release-asset/1";

    type FakeResponse = (Vec<u8>, String);

    struct FakeFetcher {
        responses: Mutex<VecDeque<Result<FakeResponse, UpdateError>>>,
        calls: Mutex<Vec<(String, String, usize)>>,
    }

    impl FakeFetcher {
        fn new() -> Self {
            Self {
                responses: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn push(&self, bytes: Vec<u8>, final_url: &str) {
            self.responses
                .lock()
                .unwrap()
                .push_back(Ok((bytes, final_url.to_owned())));
        }

        fn push_error(&self, error: UpdateError) {
            self.responses.lock().unwrap().push_back(Err(error));
        }

        fn calls(&self) -> Vec<(String, String, usize)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Fetcher for FakeFetcher {
        async fn get(
            &self,
            url: &str,
            accept: &str,
            max_bytes: usize,
        ) -> Result<FetchResponse, UpdateError> {
            self.calls
                .lock()
                .unwrap()
                .push((url.to_owned(), accept.to_owned(), max_bytes));
            let (bytes, final_url) = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("fake fetch response")?;
            Ok(FetchResponse { bytes, final_url })
        }
    }

    fn tar_header(name: &str, size: usize, typeflag: u8, checksum_ok: bool) -> [u8; 512] {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_field = format!("{size:011o}\0");
        header[124..136].copy_from_slice(size_field.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = typeflag;
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u64 = header.iter().map(|&byte| u64::from(byte)).sum();
        let checksum = if checksum_ok {
            format!("{sum:06o}\0 ")
        } else {
            "000000\0 ".to_owned()
        };
        header[148..156].copy_from_slice(checksum.as_bytes());
        header
    }

    fn tar_entry(name: &str, data: &[u8], typeflag: u8) -> Vec<u8> {
        let mut entry = Vec::new();
        entry.extend_from_slice(&tar_header(name, data.len(), typeflag, true));
        entry.extend_from_slice(data);
        let padding = (TAR_BLOCK - data.len() % TAR_BLOCK) % TAR_BLOCK;
        entry.extend(std::iter::repeat_n(0u8, padding));
        entry
    }

    fn gzip_tar(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        for entry in entries {
            encoder.write_all(entry).unwrap();
        }
        encoder.write_all(&[0u8; 1024]).unwrap();
        encoder.finish().unwrap()
    }

    fn sha256_digest(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut hex = String::new();
        for byte in digest {
            use fmt::Write as _;
            write!(hex, "{byte:02x}").unwrap();
        }
        format!("sha256:{hex}")
    }

    fn release_json(tag: &str, digest: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "tag_name": tag,
            "assets": [{
                "name": RELEASE_ASSET,
                "browser_download_url": ASSET_URL,
                "digest": digest,
            }]
        }))
        .unwrap()
    }

    #[test]
    fn parses_tags_and_compares_versions() {
        assert_eq!(parse_tag("v1.2.3").unwrap(), Version::new(1, 2, 3));
        assert_eq!(parse_tag("1.2.3").unwrap(), Version::new(1, 2, 3));
        assert!(parse_tag("v1.2.3-rc.1").unwrap() < Version::new(1, 2, 3));
        assert!(parse_tag("latest").is_err());
        assert!(parse_tag("v1.2").is_err());
        assert_eq!(
            current_version().unwrap(),
            Version::parse(env!("CARGO_PKG_VERSION")).unwrap()
        );
    }

    #[test]
    fn release_metadata_requires_exact_asset_and_valid_sha256_digest() {
        let digest = format!("sha256:{}", "A".repeat(64));
        let release = parse_release(&release_json("v0.3.0", &digest)).unwrap();
        assert_eq!(release.version, Version::new(0, 3, 0));
        assert_eq!(release.asset_url, ASSET_URL);
        assert_eq!(release.digest, "a".repeat(64));
        let fallback = parse_release(
            &serde_json::to_vec(&json!({
                "tag_name": "v0.3.0",
                "assets": [{
                    "name": RELEASE_ASSET,
                    "browser_download_url": "",
                    "url": ASSET_URL,
                    "digest": digest,
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(fallback.asset_url, ASSET_URL);
        for (body, expected) in [
            (serde_json::to_vec(&json!({"tag_name": "v0.3.0", "assets": [{"name": RELEASE_ASSET, "browser_download_url": ASSET_URL}]})).unwrap(), "digest"),
            (release_json("v0.3.0", "sha256:1234"), "digest"),
            (release_json("v0.3.0", "md5:abc"), "digest"),
            (serde_json::to_vec(&json!({"tag_name": "v0.3.0", "assets": [{"name": "other.tar.gz", "browser_download_url": ASSET_URL, "digest": digest}]})).unwrap(), "does not provide"),
            (serde_json::to_vec(&json!({"tag_name": "v0.3.0", "assets": [
                {"name": RELEASE_ASSET, "browser_download_url": ASSET_URL, "digest": digest},
                {"name": RELEASE_ASSET, "browser_download_url": ASSET_URL, "digest": digest}
            ]})).unwrap(), "duplicate"),
            (serde_json::to_vec(&json!({"tag_name": "v0.3.0", "assets": [{"name": RELEASE_ASSET, "browser_download_url": "https://evil.example/a.tgz", "digest": digest}]})).unwrap(), "trusted"),
            (serde_json::to_vec(&json!({"tag_name": "v0.3.0", "assets": [{"name": RELEASE_ASSET, "url": "http://github.com/a.tgz", "digest": digest}]})).unwrap(), "trusted"),
            (serde_json::to_vec(&json!({"tag_name": "latest", "assets": []})).unwrap(), "semver"),
            (b"not json SECRET".to_vec(), "invalid"),
        ] {
            let error = parse_release(&body).unwrap_err().to_string();
            assert!(error.contains(expected), "{error:?} missing {expected:?}");
            assert!(!error.contains("SECRET"));
            assert!(!error.contains("https://"));
        }
    }

    #[test]
    fn only_trusted_github_https_urls_are_accepted() {
        for url in [
            RELEASE_API_URL,
            ASSET_URL,
            FINAL_ASSET_URL,
            "https://objects.githubusercontent.com/a",
            "https://api.github.com:443/repos/seyallius/arise",
        ] {
            assert!(validate_trusted_url(url).is_ok(), "{url}");
        }
        for url in [
            "http://github.com/a",
            "https://evil.example/a",
            "https://api.github.com.evil.example/a",
            "https://user@api.github.com/a",
            "https://api.github.com:8443/a",
            "https://api.github.com@evil.example/a",
            "file:///etc/passwd",
        ] {
            assert!(validate_trusted_url(url).is_err(), "{url}");
        }
    }

    #[tokio::test]
    async fn prepares_verified_release_archive_from_trusted_fetches() {
        let binary = b"\x7fELF-test-binary".to_vec();
        let archive = gzip_tar(&[
            tar_entry("arise-linux-x86_64/", b"", b'5'),
            tar_entry(EXECUTABLE_ENTRY, &binary, b'0'),
            tar_entry("arise-linux-x86_64/README.md", b"docs", b'0'),
        ]);
        let fetcher = FakeFetcher::new();
        fetcher.push(release_json("v0.3.0", &sha256_digest(&archive)), API_URL);
        fetcher.push(archive, FINAL_ASSET_URL);
        let prepared = prepare_update(&fetcher, &Version::new(0, 2, 3))
            .await
            .unwrap();
        match prepared {
            Prepared::Ready {
                version,
                binary: extracted,
            } => {
                assert_eq!(version, Version::new(0, 3, 0));
                assert_eq!(extracted, binary);
            }
            Prepared::UpToDate => panic!("expected update"),
        }
        let calls = fetcher.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0],
            (API_URL.into(), API_ACCEPT.into(), MAX_RELEASE_JSON)
        );
        assert_eq!(
            calls[1],
            (ASSET_URL.into(), ASSET_ACCEPT.into(), MAX_COMPRESSED)
        );
    }

    #[tokio::test]
    async fn current_or_newer_release_does_not_download_or_change_anything() {
        for tag in ["v0.2.3", "v0.2.2"] {
            let fetcher = FakeFetcher::new();
            fetcher.push(
                release_json(tag, &format!("sha256:{}", "0".repeat(64))),
                API_URL,
            );
            assert!(matches!(
                prepare_update(&fetcher, &Version::new(0, 2, 3))
                    .await
                    .unwrap(),
                Prepared::UpToDate
            ));
            assert_eq!(fetcher.calls().len(), 1);
        }
        for body in [
            serde_json::to_vec(&json!({"tag_name": "v0.2.3", "assets": []})).unwrap(),
            serde_json::to_vec(&json!({
                "tag_name": "v0.2.3",
                "assets": [{"name": RELEASE_ASSET, "browser_download_url": ASSET_URL}]
            }))
            .unwrap(),
        ] {
            let fetcher = FakeFetcher::new();
            fetcher.push(body, API_URL);
            assert!(matches!(
                prepare_update(&fetcher, &Version::new(0, 2, 3))
                    .await
                    .unwrap(),
                Prepared::UpToDate
            ));
            assert_eq!(fetcher.calls().len(), 1);
        }
    }

    #[tokio::test]
    async fn check_only_reads_the_tag_without_downloading_an_asset() {
        let fetcher = FakeFetcher::new();
        let body = serde_json::to_vec(&json!({"tag_name": "v0.3.0", "assets": []})).unwrap();
        fetcher.push(body, API_URL);
        assert_eq!(
            latest_version(&fetcher).await.unwrap(),
            Version::new(0, 3, 0)
        );
        assert_eq!(fetcher.calls().len(), 1);
        assert_eq!(fetcher.calls()[0].1, API_ACCEPT);
    }

    #[tokio::test]
    async fn digest_mismatch_and_untrusted_final_url_fail_sanitized() {
        let binary = b"binary".to_vec();
        let archive = gzip_tar(&[tar_entry(EXECUTABLE_ENTRY, &binary, b'0')]);
        let fetcher = FakeFetcher::new();
        fetcher.push(
            release_json("v0.3.0", &format!("sha256:{}", "0".repeat(64))),
            API_URL,
        );
        fetcher.push(archive.clone(), FINAL_ASSET_URL);
        let error = prepare_update(&fetcher, &Version::new(0, 2, 3))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("digest"));

        let fetcher = FakeFetcher::new();
        fetcher.push(release_json("v0.3.0", &sha256_digest(&archive)), API_URL);
        fetcher.push(archive.clone(), "https://evil.example/SECRET?token=SECRET");
        let error = prepare_update(&fetcher, &Version::new(0, 2, 3))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("trusted"));
        assert!(!error.contains("SECRET"));
        assert!(!error.contains("evil"));
        assert!(!error.contains("https://"));

        let fetcher = FakeFetcher::new();
        fetcher.push_error(UpdateError::new("GitHub request failed"));
        let error = prepare_update(&fetcher, &Version::new(0, 2, 3))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, "GitHub request failed");
    }

    #[test]
    fn extracts_exactly_the_expected_executable_from_gzip_tar() {
        let binary = b"\x7fELF-payload".to_vec();
        let archive = gzip_tar(&[
            tar_entry("arise-linux-x86_64/", b"", b'5'),
            tar_entry("arise-linux-x86_64/LICENSE", b"MIT", b'0'),
            tar_entry(EXECUTABLE_ENTRY, &binary, b'0'),
        ]);
        assert_eq!(extract_executable(&archive).unwrap(), binary);
    }

    #[test]
    fn rejects_missing_duplicate_malformed_and_oversized_tar_entries() {
        let binary = b"payload".to_vec();
        let missing = gzip_tar(&[tar_entry("arise-linux-x86_64/README.md", b"x", b'0')]);
        assert!(extract_executable(&missing)
            .unwrap_err()
            .to_string()
            .contains("missing"));

        let duplicate = gzip_tar(&[
            tar_entry(EXECUTABLE_ENTRY, &binary, b'0'),
            tar_entry(EXECUTABLE_ENTRY, &binary, b'0'),
        ]);
        assert!(extract_executable(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("duplicate"));

        let symlink = gzip_tar(&[tar_entry(EXECUTABLE_ENTRY, b"elsewhere", b'2')]);
        assert!(extract_executable(&symlink)
            .unwrap_err()
            .to_string()
            .contains("regular file"));

        let traversal = gzip_tar(&[
            tar_entry("../escape", b"data", b'0'),
            tar_entry(EXECUTABLE_ENTRY, &binary, b'0'),
        ]);
        assert!(extract_executable(&traversal)
            .unwrap_err()
            .to_string()
            .contains("malformed"));
        let absolute = gzip_tar(&[
            tar_entry("/tmp/escape", b"data", b'0'),
            tar_entry(EXECUTABLE_ENTRY, &binary, b'0'),
        ]);
        assert!(extract_executable(&absolute)
            .unwrap_err()
            .to_string()
            .contains("malformed"));

        let empty = gzip_tar(&[tar_entry(EXECUTABLE_ENTRY, b"", b'0')]);
        assert!(extract_executable(&empty)
            .unwrap_err()
            .to_string()
            .contains("empty"));

        let mut bad_header = tar_header(EXECUTABLE_ENTRY, binary.len(), b'0', false);
        bad_header[156] = b'0';
        let malformed = gzip_tar(&[{
            let mut entry = bad_header.to_vec();
            entry.extend_from_slice(&binary);
            entry.extend(std::iter::repeat_n(0u8, 505));
            entry
        }]);
        assert!(extract_executable(&malformed)
            .unwrap_err()
            .to_string()
            .contains("malformed"));

        let mut oversized = Vec::new();
        oversized.extend_from_slice(&tar_header(EXECUTABLE_ENTRY, MAX_BINARY + 1, b'0', true));
        let oversized = gzip_tar(&[oversized]);
        assert!(extract_executable(&oversized)
            .unwrap_err()
            .to_string()
            .contains("32 MiB"));

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&tar_header(EXECUTABLE_ENTRY, 10, b'0', true))
            .unwrap();
        encoder.write_all(b"short").unwrap();
        let truncated = encoder.finish().unwrap();
        assert!(extract_executable(&truncated)
            .unwrap_err()
            .to_string()
            .contains("malformed"));

        let huge = vec![0u8; MAX_COMPRESSED + 1];
        assert!(extract_executable(&huge)
            .unwrap_err()
            .to_string()
            .contains("32 MiB"));
    }
}
