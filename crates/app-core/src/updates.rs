//! Verified release metadata and binary transport shared by desktop and mobile.
use crate::{http::github, persistence::write_bytes_atomic, preferences::AppLanguage};
use reqwest::header::{ACCEPT, USER_AGENT};
use serde::Deserialize;
use std::{cmp::Ordering, path::PathBuf};
use std::time::Duration;
const GITEE_RELEASES_URL: &str = "https://gitee.com/api/v5/repos/TortoTech/torto/releases";
pub const RELEASE_DOWNLOAD_PREFIX: &str = "/TortoTech/torto/releases/download/";
pub const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
const CHINESE_RELEASE_NOTES_SUMMARY: &str = "中文更新说明";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinuxPackage {
    Deb,
    Rpm,
    AppImage,
    Flatpak,
    Archive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    WindowsX64,
    WindowsPortableX64,
    AndroidArm64,
    AndroidX64,
    IosArm64,
    MacosArm64,
    MacosX64,
    LinuxX64(LinuxPackage),
    LinuxArm64(LinuxPackage),
}
impl Platform {
    pub const ALL: [Self; 17] = [
        Self::WindowsX64, Self::WindowsPortableX64, Self::AndroidArm64, Self::AndroidX64,
        Self::IosArm64, Self::MacosArm64, Self::MacosX64,
        Self::LinuxX64(LinuxPackage::Deb),
        Self::LinuxX64(LinuxPackage::Rpm),
        Self::LinuxX64(LinuxPackage::AppImage),
        Self::LinuxX64(LinuxPackage::Flatpak),
        Self::LinuxX64(LinuxPackage::Archive),
        Self::LinuxArm64(LinuxPackage::Deb),
        Self::LinuxArm64(LinuxPackage::Rpm),
        Self::LinuxArm64(LinuxPackage::AppImage),
        Self::LinuxArm64(LinuxPackage::Flatpak),
        Self::LinuxArm64(LinuxPackage::Archive),
    ];
    pub fn is_linux(self) -> bool {
        matches!(self, Self::LinuxX64(_) | Self::LinuxArm64(_))
    }
    pub fn is_macos(self) -> bool {
        matches!(self, Self::MacosArm64 | Self::MacosX64)
    }
    pub fn suffix(self) -> &'static str {
        match self {
            Self::WindowsX64 => "-x86_64.msi",
            Self::WindowsPortableX64 => "-windows-x86_64-portable.zip",
            Self::AndroidArm64 => "-android-arm64-v8a.apk",
            Self::AndroidX64 => "-android-x86_64.apk",
            Self::IosArm64 => "-ios-arm64.ipa",
            Self::MacosArm64 => "-macos-arm64.zip",
            Self::MacosX64 => "-macos-x86_64.zip",
            Self::LinuxX64(LinuxPackage::Deb) => "-linux-amd64.deb",
            Self::LinuxX64(LinuxPackage::Rpm) => "-linux-amd64.rpm",
            Self::LinuxX64(LinuxPackage::AppImage) => "-linux-amd64.AppImage",
            Self::LinuxX64(LinuxPackage::Flatpak) => "-linux-amd64.flatpak",
            Self::LinuxX64(LinuxPackage::Archive) => "-linux-amd64.tar.gz",
            Self::LinuxArm64(LinuxPackage::Deb) => "-linux-arm64.deb",
            Self::LinuxArm64(LinuxPackage::Rpm) => "-linux-arm64.rpm",
            Self::LinuxArm64(LinuxPackage::AppImage) => "-linux-arm64.AppImage",
            Self::LinuxArm64(LinuxPackage::Flatpak) => "-linux-arm64.flatpak",
            Self::LinuxArm64(LinuxPackage::Archive) => "-linux-arm64.tar.gz",
        }
    }
    pub fn name(self, version: &str) -> String {
        format!("Torto-{version}{}", self.suffix())
    }
    pub fn manifest(self) -> Option<&'static str> {
        Some(match self {
            Self::LinuxX64(_) | Self::LinuxArm64(_) => return None,
            Self::WindowsX64 => "torto-update.json",
            Self::WindowsPortableX64 => "torto-windows-portable-update.json",
            Self::MacosArm64 => "torto-macos-arm64-update.json",
            Self::MacosX64 => "torto-macos-x86_64-update.json",
            // Keep the original ARM64 marker for installed clients; x86_64
            // needs its own marker because each manifest names one APK.
            Self::AndroidArm64 => "torto-android-update.json",
            Self::AndroidX64 => "torto-android-x86_64-update.json",
            Self::IosArm64 => "torto-ios-arm64-update.json",
        })
    }
}
#[derive(Clone, Copy)]
pub enum UpdateSource {
    Automatic,
    Github,
    Gitee,
}
pub mod macos_auth;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateRelease {
    pub version: String,
    pub notes: String,
    pub asset: UpdateAsset,
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub macos_signature: Option<macos_auth::SignedUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateAsset {
    pub name: String,
    pub url: String,
    /// Supplied by GitHub's release metadata; a Gitee-only check has no ID.
    pub github_asset_id: Option<u64>,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DownloadedUpdate {
    pub release: UpdateRelease,
    pub installer_path: PathBuf,
}

pub fn localized_release_notes(markdown: &str, language: AppLanguage) -> &str {
    let Some((english, details)) = markdown.split_once("<details>") else {
        return markdown;
    };
    let details = details.trim_start();
    let Some(summary_and_rest) = details.strip_prefix("<summary>") else {
        return markdown;
    };
    let Some((summary, chinese_and_rest)) = summary_and_rest.split_once("</summary>") else {
        return markdown;
    };
    if summary.trim() != CHINESE_RELEASE_NOTES_SUMMARY {
        return markdown;
    }
    let Some((chinese, _)) = chinese_and_rest.split_once("</details>") else {
        return markdown;
    };

    let localized = match language.resolved() {
        AppLanguage::SimplifiedChinese => chinese.trim(),
        AppLanguage::English => english.trim(),
        AppLanguage::System => unreachable!(),
    };
    if localized.is_empty() {
        markdown
    } else {
        localized
    }
}

pub async fn check_for_update_version(current: &str) -> Result<Option<UpdateRelease>, String> {
    check_release(current, Platform::WindowsX64, UpdateSource::Automatic).await
}
pub async fn check_release(
    current: &str,
    platform: Platform,
    source: UpdateSource,
) -> Result<Option<UpdateRelease>, String> {
    check_release_with_channel(current, platform, source, false).await
}

pub async fn check_release_with_channel(
    current: &str,
    platform: Platform,
    source: UpdateSource,
    include_prerelease: bool,
) -> Result<Option<UpdateRelease>, String> {
    let current = AppVersion::parse(current)?;
    let client = crate::http::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| error.to_string())?;
    match source {
        UpdateSource::Github => check_github_channel(&client, &current, platform, include_prerelease).await,
        UpdateSource::Gitee => check_gitee_channel(&client, &current, platform, include_prerelease).await,
        UpdateSource::Automatic if platform.is_linux() => {
            check_github_channel(&client, &current, platform, include_prerelease).await
        }
        UpdateSource::Automatic => {
            let (a, b) = futures_util::future::join(
                check_github_channel(&client, &current, platform, include_prerelease),
                check_gitee_channel(&client, &current, platform, include_prerelease),
            )
            .await;
            select_update(a, b)
        }
    }
}

async fn read_signature_body(mut response: reqwest::Response, expected: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() + chunk.len() > 8192 {
            return Err("Update signature exceeds 8 KiB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != expected {
        return Err("Incomplete update signature".into());
    }
    Ok(bytes)
}
async fn read_metadata<T:serde::de::DeserializeOwned>(mut response:reqwest::Response)->Result<T,String>{
    let mut bytes=Vec::new();while let Some(chunk)=response.chunk().await.map_err(|e|e.to_string())?{if bytes.len()+chunk.len()>2*1024*1024{return Err("Release metadata exceeds 2 MiB".into());}bytes.extend_from_slice(&chunk);}
    serde_json::from_slice(&bytes).map_err(|e|e.to_string())
}
async fn read_release_candidates<T: serde::de::DeserializeOwned>(
    request: impl Fn() -> reqwest::RequestBuilder,
    current: &AppVersion,
    include_prerelease: bool,
    version: impl Fn(&T) -> Option<AppVersion>,
) -> Result<Vec<T>, String> {
    const PAGE_SIZE: usize = 5;
    tokio::time::timeout(Duration::from_secs(20), async {
        for page in 1..=10 {
            let response = request()
                .query(&[("per_page", PAGE_SIZE), ("page", page)])
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| error.to_string())?;
            let batch: Vec<T> = read_metadata(response).await?;
            // Gitee Beta checks rank only the first page, including stable releases.
            if include_prerelease {
                return Ok(newer_releases(batch, current, version));
            }
            let complete = batch.len() < PAGE_SIZE;
            // Both lists are newest first. Stop even when already up to date.
            if let Some((release, latest)) = batch.into_iter().find_map(|r| version(&r).map(|v| (r, v))) {
                return Ok(if latest > *current { vec![release] } else { Vec::new() });
            }
            if complete {
                return Ok(Vec::new());
            }
        }
        Err("Release list exceeds the page limit".into())
    })
    .await
    .map_err(|_| "Release list timed out".to_string())?
}

fn eligible_version(tag: &str, draft: bool, prerelease: bool, include_prerelease: bool) -> Option<AppVersion> {
    if draft || (!include_prerelease && prerelease) {
        return None;
    }
    let version = AppVersion::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
    (include_prerelease || !version.is_prerelease()).then_some(version)
}

fn newer_releases<T>(
    releases: Vec<T>,
    current: &AppVersion,
    version: impl Fn(&T) -> Option<AppVersion>,
) -> Vec<T> {
    let mut candidates: Vec<_> = releases.into_iter().filter_map(|release| {
        let version = version(&release)?;
        (&version > current).then_some((version, release))
    }).collect();
    candidates.sort_by(|(a, _), (b, _)| b.cmp(a));
    candidates.into_iter().map(|(_, release)| release).collect()
}

pub async fn check_github_platform(
    client: &reqwest::Client,
    current: &str,
    platform: Platform,
) -> Result<Option<UpdateRelease>, String> {
    check_github_channel(client, &AppVersion::parse(current)?, platform, false).await
}

fn github_beta_request(client: &reqwest::Client) -> reqwest::RequestBuilder {
    github::json_request(client, &github::TORTO.releases_url()).query(&[("per_page", 1)])
}

async fn check_github_channel(
    client: &reqwest::Client,
    current: &AppVersion,
    platform: Platform,
    include_prerelease: bool,
) -> Result<Option<UpdateRelease>, String> {
    if include_prerelease {
        let response = github_beta_request(client)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| error.to_string())?;
        let releases: Vec<GitHubRelease> = read_metadata(response).await?;
        return match releases.into_iter().next() {
            Some(release) => github_candidate(client, release, current, platform, true).await,
            None => Ok(None),
        };
    }

    let version = |r: &GitHubRelease| eligible_version(&r.tag_name, r.draft, r.prerelease, false);
    let response = github::json_request(client, &github::TORTO.latest_release_url())
        .send().await.map_err(|error| error.to_string())?;
    if response.status() != reqwest::StatusCode::NOT_FOUND {
        let release: GitHubRelease = read_metadata(response.error_for_status().map_err(|error| error.to_string())?).await?;
        if version(&release).is_some() {
            return github_candidate(client, release, current, platform, false).await;
        }
    }
    let url = github::TORTO.releases_url();
    let releases = read_release_candidates(
        || github::json_request(client, &url), current, false, version,
    ).await?;
    match releases.into_iter().next() {
        Some(release) => github_candidate(client, release, current, platform, false).await,
        None => Ok(None),
    }
}

async fn github_candidate(
    client: &reqwest::Client,
    release: GitHubRelease,
    current: &AppVersion,
    platform: Platform,
    include_prerelease: bool,
) -> Result<Option<UpdateRelease>, String> {
    let signature_name = format!("{}.sig.json", platform.name(release.tag_name.trim_start_matches('v')));
    let signature = release.assets.iter().find(|a| a.name == signature_name)
        .map(|a| (a.id, a.name.clone(), a.browser_download_url.clone(), a.size));
    let tag = release.tag_name.clone();
    let mut update = release_from_github_channel(release, current, platform, include_prerelease)?;
    if let Some(u) = update.as_mut().filter(|_| platform.is_macos()) {
        let (id, name, url, size) = signature.ok_or("The release is missing its signed macOS update manifest")?;
        validate_release_url(&url, "github.com", &tag, &name)?;
        if id == 0 || size == 0 || size > 8192 {
            return Err("Invalid update signature attachment".into());
        }
        let response = github::asset_request(client, &github::TORTO.asset_url(id))
            .send().await.map_err(|e| e.to_string())?
            .error_for_status().map_err(|e| e.to_string())?;
        let bytes = read_signature_body(response, size).await?;
        u.macos_signature = Some(serde_json::from_slice(&bytes).map_err(|e| e.to_string())?);
        macos_auth::verify_release(u)?;
    }
    Ok(update)
}

pub async fn check_gitee_platform(
    client: &reqwest::Client,
    current: &str,
    platform: Platform,
) -> Result<Option<UpdateRelease>, String> {
    check_gitee_channel(client, &AppVersion::parse(current)?, platform, false).await
}

fn gitee_releases_request(client: &reqwest::Client) -> reqwest::RequestBuilder {
    // Gitee's /latest includes prereleases, and its list defaults to oldest first.
    client.get(GITEE_RELEASES_URL)
        .header(USER_AGENT, concat!("Torto/", env!("CARGO_PKG_VERSION")))
        .query(&[("direction", "desc")])
}

async fn check_gitee_channel(
    client: &reqwest::Client,
    current: &AppVersion,
    platform: Platform,
    include_prerelease: bool,
) -> Result<Option<UpdateRelease>, String> {
    if platform.is_linux() { return Ok(None); }
    let version = |r: &GiteeRelease| eligible_version(&r.tag_name, r.draft, r.prerelease, include_prerelease);
    let releases = read_release_candidates(
        || gitee_releases_request(client), current, include_prerelease, version,
    ).await?;
    let mut failure = None;
    for release in releases {
        match gitee_candidate(client, release, current, platform, include_prerelease).await {
            Ok(Some(update)) => return Ok(Some(update)),
            Ok(None) => {}
            Err(error) => { failure.get_or_insert(error); }
        }
    }
    failure.map_or(Ok(None), Err)
}

async fn gitee_candidate(
    client: &reqwest::Client,
    release: GiteeRelease,
    current: &AppVersion,
    platform: Platform,
    include_prerelease: bool,
) -> Result<Option<UpdateRelease>, String> {
    if !eligible_version(&release.tag_name, release.draft, release.prerelease, include_prerelease)
        .is_some_and(|version| &version > current)
    {
        return Ok(None);
    }
    // The sync job uploads this marker last. If this platform's marker is absent,
    // no update is ready for this platform on Gitee yet.
    let Some(marker) = platform.manifest() else { return Ok(None) };
    let Some(marker_url) = release
        .assets
        .iter()
        .find(|asset| asset.name == marker)
        .map(|asset| asset.browser_download_url.clone())
    else {
        return Ok(None);
    };
    validate_release_url(
        &marker_url,
        "gitee.com",
        &release.tag_name,
        marker,
    )?;
    let mut response = client
        .get(&marker_url)
        .send()
        .await
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        if bytes.len() + chunk.len() > 16 * 1024 {
            return Err("The Gitee update manifest is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let manifest =
        serde_json::from_slice::<GiteeManifest>(&bytes).map_err(|error| error.to_string())?;
    release_from_gitee_channel(release, manifest, current, platform, include_prerelease)
}

pub fn select_update(
    github: Result<Option<UpdateRelease>, String>,
    gitee: Result<Option<UpdateRelease>, String>,
) -> Result<Option<UpdateRelease>, String> {
    match (github, gitee) {
        (Ok(Some(first)), Ok(Some(second))) => {
            if first.version == second.version
                && (first.asset.name != second.asset.name
                    || first.asset.size != second.asset.size
                    || first.asset.sha256 != second.asset.sha256)
            {
                return Err("GitHub and Gitee disagree about the installer checksum".into());
            }
            if AppVersion::parse(&second.version)? > AppVersion::parse(&first.version)? {
                Ok(Some(second))
            } else {
                Ok(Some(first))
            }
        }
        (Ok(Some(update)), _) | (_, Ok(Some(update))) => Ok(Some(update)),
        (Ok(None), _) | (_, Ok(None)) => Ok(None),
        (Err(first), Err(second)) => Err(format!("GitHub: {first}\nGitee: {second}")),
    }
}

pub async fn download_update(release: UpdateRelease) -> Result<DownloadedUpdate, String> {
    download_update_progress(release, std::sync::Arc::new(|_| {})).await
}
pub async fn download_update_progress(
    release: UpdateRelease,
    progress: std::sync::Arc<dyn Fn(u8) + Send + Sync>,
) -> Result<DownloadedUpdate, String> {
    validate_asset(&release.asset)?;
    macos_auth::verify_release(&release)?;
    AppVersion::parse(&release.version)?;
    if !Platform::ALL.iter().any(|p|release.asset.name==p.name(&release.version)){return Err("Installer version does not match release".into());}
    let project=crate::environment::paths().ok_or_else(||"Unable to resolve the local update directory".to_owned())?;
    let path=project.cache_dir().join("updates").join(&release.version).join(&release.asset.name);
    let cached=DownloadedUpdate{release:release.clone(),installer_path:path.clone()};
    if verify_installer_file(&cached).is_ok(){progress(100);return Ok(cached);}
    let client = installer_client()?;
    let bytes = download_with_fallback(&release.asset, |url| {
        let client = &client;
        let asset = &release.asset;
        let progress = progress.clone();
        async move {
            crate::http::fetch_sized_body(
                installer_request(client, &url),
                asset.size,
                MAX_INSTALLER_BYTES,
                move |p| progress(p),
            )
            .await
        }
    })
    .await?;
    write_bytes_atomic(&path, &bytes).map_err(|error| error.to_string())?;
    Ok(DownloadedUpdate {
        release,
        installer_path: path,
    })
}

pub fn installer_client() -> Result<reqwest::Client, String> {
    crate::http::download_builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 8 || !trusted_download_redirect(attempt.url()) {
                attempt.error("Untrusted installer redirect")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|error| error.to_string())
}

pub fn trusted_download_redirect(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && (github::TORTO.is_asset_url(url)
            || matches!(
                url.host_str(),
                Some(
                    "github.com"
                        | "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                        | "gitee.com"
                        | "foruda.gitee.com"
                )
            ))
}

pub async fn download_with_fallback<F, Fut>(
    asset: &UpdateAsset,
    mut fetch: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<u8>, String>>,
{
    validate_asset(asset)?;
    let mut alternative = reqwest::Url::parse(&asset.url).map_err(|error| error.to_string())?;
    let host = if alternative.host_str() == Some("github.com") {
        "gitee.com"
    } else {
        "github.com"
    };
    alternative
        .set_host(Some(host))
        .map_err(|error| error.to_string())?;
    let mut errors = Vec::new();
    let mut urls = Vec::with_capacity(3);
    if let Some(id) = asset.github_asset_id {
        urls.push(github::TORTO.asset_url(id));
    }
    urls.push(asset.url.clone());
    // iOS and Linux packages are never mirrored to Gitee.
    if !asset.name.ends_with(Platform::IosArm64.suffix()) && !asset.name.contains("-linux-") {
        urls.push(alternative.to_string());
    }
    for url in urls {
        let result = fetch(url).await.and_then(|bytes| {
            verify_installer_bytes(asset, &bytes)?;
            Ok(bytes)
        });
        match result {
            Ok(bytes) => return Ok(bytes),
            Err(error) => errors.push(error),
        }
    }
    Err(errors.join("\n"))
}

pub async fn download_installer_bytes(
    client: &reqwest::Client,
    url: String,
    asset: &UpdateAsset,
) -> Result<Vec<u8>, String> {
    crate::http::fetch_sized_body(
        installer_request(client, &url),
        asset.size,
        MAX_INSTALLER_BYTES,
        |_| {},
    )
    .await
}

pub fn installer_request(client: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
    if reqwest::Url::parse(url).is_ok_and(|url| github::TORTO.is_asset_url(&url)) {
        github::asset_request(client, url)
    } else {
        client
            .get(url)
            .header(USER_AGENT, concat!("Torto/", env!("CARGO_PKG_VERSION")))
            .header(ACCEPT, "application/octet-stream")
    }
}

pub fn verify_installer_file(update: &DownloadedUpdate) -> Result<(), String> {
    use std::io::Read;
    macos_auth::verify_release(&update.release)?;
    let file=std::fs::File::open(&update.installer_path).map_err(|e|e.to_string())?;
    if file.metadata().map_err(|e|e.to_string())?.len()!=update.release.asset.size{return Err("Cached installer size mismatch".into());}
    let mut bytes=Vec::new();file.take(MAX_INSTALLER_BYTES+1).read_to_end(&mut bytes).map_err(|e|e.to_string())?;
    verify_installer_bytes(&update.release.asset, &bytes)
}

pub fn verify_installer_bytes(asset: &UpdateAsset, bytes: &[u8]) -> Result<(), String> {
    crate::http::verify_sized_sha256(bytes, asset.size, MAX_INSTALLER_BYTES, &asset.sha256)
}

pub fn release_from_github(
    release: GitHubRelease,
    current: &str,
) -> Result<Option<UpdateRelease>, String> {
    release_from_github_platform(release, current, Platform::WindowsX64)
}
pub fn release_from_github_platform(
    release: GitHubRelease,
    current_version: &str,
    platform: Platform,
) -> Result<Option<UpdateRelease>, String> {
    release_from_github_channel(release, &AppVersion::parse(current_version)?, platform, false)
}

fn release_from_github_channel(
    release: GitHubRelease,
    current: &AppVersion,
    platform: Platform,
    include_prerelease: bool,
) -> Result<Option<UpdateRelease>, String> {
    let Some(latest) = eligible_version(&release.tag_name, release.draft, release.prerelease, include_prerelease)
        .filter(|version| version > current)
    else {
        return Ok(None);
    };
    let expected_name = platform.name(&latest.to_string());
    let asset = release
        .assets
        .into_iter()
        .find(|asset| {
            if platform == Platform::IosArm64 || platform.is_linux() {
                asset.name == expected_name
            } else {
                asset.name.ends_with(platform.suffix())
            }
        });
    let Some(asset) = asset else {
        // Releases can be published before every platform's installer is uploaded,
        // or without shipping an installer for this platform at all.
        return Ok(None);
    };
    validate_release_url(
        &asset.browser_download_url,
        "github.com",
        &release.tag_name,
        &asset.name,
    )?;
    let digest = asset
        .digest
        .and_then(|digest| digest.strip_prefix("sha256:").map(str::to_owned))
        .ok_or_else(|| "The installer does not include a SHA-256 digest".to_string())?
        .to_ascii_lowercase();
    let update = UpdateRelease {
        version: latest.to_string(),
        notes: release
            .body
            .filter(|body| !body.trim().is_empty())
            .unwrap_or_else(|| "This release does not include release notes.".into()),
        macos_signature: None,
        asset: UpdateAsset {
            name: asset.name,
            url: asset.browser_download_url,
            github_asset_id: Some(asset.id),
            sha256: digest,
            size: asset.size,
        },
    };
    validate_asset(&update.asset)?;
    if update.asset.name != expected_name {
        return Err("The installer does not match the release version".into());
    }
    Ok(Some(update))
}

pub fn release_from_gitee(
    release: GiteeRelease,
    manifest: GiteeManifest,
    current: &str,
) -> Result<Option<UpdateRelease>, String> {
    release_from_gitee_platform(release, manifest, current, Platform::WindowsX64)
}
pub fn release_from_gitee_platform(
    release: GiteeRelease,
    manifest: GiteeManifest,
    current: &str,
    platform: Platform,
) -> Result<Option<UpdateRelease>, String> {
    release_from_gitee_channel(release, manifest, &AppVersion::parse(current)?, platform, false)
}

fn release_from_gitee_channel(
    release: GiteeRelease,
    manifest: GiteeManifest,
    current: &AppVersion,
    platform: Platform,
    include_prerelease: bool,
) -> Result<Option<UpdateRelease>, String> {
    let Some(version) = eligible_version(&release.tag_name, release.draft, release.prerelease, include_prerelease)
        .filter(|version| version > current)
    else {
        return Ok(None);
    };
    if platform.is_linux() { return Ok(None); }
    if manifest.tag != release.tag_name
        || manifest.version != version.to_string()
        || manifest.asset.name != platform.name(&version.to_string())
    {
        return Err("The Gitee update manifest does not match its release".into());
    }
    let attachment = release
        .assets
        .iter()
        .find(|asset| asset.name == manifest.asset.name)
        .ok_or_else(|| "The Gitee installer has not been uploaded".to_string())?;
    validate_release_url(
        &attachment.browser_download_url,
        "gitee.com",
        &release.tag_name,
        &attachment.name,
    )?;
    let asset = UpdateAsset {
        name: manifest.asset.name,
        url: attachment.browser_download_url.clone(),
        github_asset_id: None,
        sha256: manifest.asset.sha256,
        size: manifest.asset.size,
    };
    validate_asset(&asset)?;
    let macos_signature=manifest.macos_signature;
    let update=UpdateRelease {
        version: version.to_string(),
        notes: release
            .body
            .filter(|body| !body.trim().is_empty())
            .unwrap_or_else(|| "This release does not include release notes.".into()),
        asset,
        macos_signature,
    };
    macos_auth::verify_release(&update)?;
    Ok(Some(update))
}

pub fn validate_release_url(value: &str, host: &str, tag: &str, name: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(value).map_err(|error| error.to_string())?;
    if url.scheme() != "https"
        || url.host_str() != Some(host)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default() != Some(443)
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != format!("{RELEASE_DOWNLOAD_PREFIX}{tag}/{name}")
    {
        return Err("The release download URL is not trusted".into());
    }
    Ok(())
}

pub fn validate_asset(asset: &UpdateAsset) -> Result<(), String> {
    if asset.name.contains(['/', '\\'])
        || !Platform::ALL
            .iter()
            .any(|p| asset.name.ends_with(p.suffix()))
    {
        return Err("The installer has an invalid file name".into());
    }
    if asset.size == 0 || asset.size > MAX_INSTALLER_BYTES {
        return Err("The installer has an invalid file size".into());
    }
    if asset.sha256.len() != 64 || !asset.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("The installer has an invalid SHA-256 digest".into());
    }
    let url = reqwest::Url::parse(&asset.url).map_err(|error| error.to_string())?;
    if asset
        .github_asset_id
        .is_some_and(|id| id == 0 || url.host_str() != Some("github.com"))
    {
        return Err("The GitHub installer asset ID is invalid".into());
    }
    if asset.name.contains("-linux-") && url.host_str() != Some("github.com") {
        return Err("Linux updates are only published on GitHub".into());
    }
    if !matches!(url.host_str(), Some("github.com" | "gitee.com")) {
        return Err("The installer download URL is not trusted".into());
    }
    let suffix = url
        .path()
        .strip_prefix(RELEASE_DOWNLOAD_PREFIX)
        .ok_or_else(|| "The installer URL has an invalid repository".to_string())?;
    let (tag, _) = suffix
        .split_once('/')
        .ok_or_else(|| "Missing release tag".to_string())?;
    let version = AppVersion::parse(tag.trim_start_matches('v'))?;
    if !Platform::ALL
        .iter()
        .any(|p| asset.name == p.name(&version.to_string()))
    {
        return Err("The installer file name does not match the URL version".into());
    }
    validate_release_url(
        &asset.url,
        url.host_str().unwrap_or_default(),
        tag,
        &asset.name,
    )
}

#[derive(Deserialize)]
pub struct GiteeRelease {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    pub body: Option<String>,
    pub prerelease: bool,
    pub assets: Vec<GiteeAsset>,
}

#[derive(Deserialize)]
pub struct GiteeAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Deserialize)]
pub struct GiteeManifest {
    pub version: String,
    pub tag: String,
    pub asset: ManifestAsset,
    #[serde(default)]
    pub macos_signature: Option<macos_auth::SignedUpdate>,
}

#[derive(Deserialize)]
pub struct ManifestAsset {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub body: Option<String>,
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
pub struct GitHubAsset {
    pub id: u64,
    pub name: String,
    pub browser_download_url: String,
    pub digest: Option<String>,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct AppVersion(semver::Version);

impl AppVersion {
    pub fn parse(value: &str) -> Result<Self, String> {
        semver::Version::parse(value).map(Self)
            .map_err(|_| format!("Unsupported application version: {value}"))
    }

    pub fn is_prerelease(&self) -> bool {
        !self.0.pre.is_empty()
    }
}

impl PartialEq for AppVersion {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for AppVersion {}

impl PartialOrd for AppVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AppVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp_precedence(&other.0)
    }
}

impl std::fmt::Display for AppVersion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

pub async fn check_github(
    client: &reqwest::Client,
    current: &str,
) -> Result<Option<UpdateRelease>, String> {
    check_github_platform(client, current, Platform::WindowsX64).await
}
pub async fn check_gitee(
    client: &reqwest::Client,
    current: &str,
) -> Result<Option<UpdateRelease>, String> {
    check_gitee_platform(client, current, Platform::WindowsX64).await
}
#[cfg(test)]
mod mobile_tests {
    use super::*;

    fn candidates_for_pages(include_beta: bool, pages: Vec<Vec<&'static str>>) -> Vec<String> {
        use std::io::{BufRead, BufReader, Write};
        let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/releases", server.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            for (index, releases) in pages.into_iter().enumerate() {
                let (mut stream, _) = server.accept().unwrap();
                let mut lines = BufReader::new(&mut stream).lines();
                let request = lines.next().unwrap().unwrap();
                assert_eq!(request, format!("GET /releases?per_page=5&page={} HTTP/1.1", index + 1));
                for line in lines {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                let body = serde_json::to_string(&releases).unwrap();
                write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let candidates = runtime.block_on(async {
            let client = crate::http::builder().no_proxy().build().unwrap();
            read_release_candidates(
                || client.get(&url),
                &AppVersion::parse("0.10.0").unwrap(),
                include_beta,
                |tag: &String| eligible_version(tag, false, tag.contains('-'), include_beta),
            ).await.unwrap()
        });
        worker.join().unwrap();
        candidates
    }

    #[test]
    fn github_beta_requests_only_the_first_release() {
        let request = github_beta_request(&crate::http::client()).build().unwrap();
        assert_eq!(request.url().as_str(), format!("{}?per_page=1", github::TORTO.releases_url()));
    }

    #[test]
    fn gitee_beta_checks_rank_only_the_first_five_releases() {
        let mut page = vec!["v0.10.0"; 5];
        page[..3].copy_from_slice(&["v0.11.0-beta.9", "v0.11.0-beta.10", "v0.11.0"]);
        assert_eq!(
            candidates_for_pages(true, vec![page]),
            ["v0.11.0", "v0.11.0-beta.10", "v0.11.0-beta.9"],
        );
        assert!(candidates_for_pages(true, vec![vec!["v0.10.0"; 5]]).is_empty());
    }

    #[test]
    fn stable_checks_page_only_until_the_first_stable_release() {
        let betas = vec!["v0.12.0-beta.1"; 5];
        let mut mixed = betas.clone();
        mixed[1] = "v0.11.0";
        mixed[2] = "v0.10.1";
        assert_eq!(candidates_for_pages(false, vec![betas, mixed]), ["v0.11.0"]);
        assert!(candidates_for_pages(false, vec![vec!["v0.10.0"; 5]]).is_empty());
        assert!(candidates_for_pages(false, vec![vec!["v0.11.0-beta.1"]]).is_empty());
    }

    #[test]
    fn gitee_lists_newest_first_for_both_channels() {
        let request = gitee_releases_request(&crate::http::client()).build().unwrap();
        assert_eq!(request.url().as_str(), format!("{GITEE_RELEASES_URL}?direction=desc"));
    }

    #[test]
    fn prereleases_follow_semver_precedence() {
        let versions = ["0.10.0", "0.11.0-beta.1", "0.11.0-beta.2",
            "0.11.0-beta.10", "0.11.0-rc.1", "0.11.0"];
        for pair in versions.windows(2) {
            assert!(AppVersion::parse(pair[0]).unwrap() < AppVersion::parse(pair[1]).unwrap());
        }
        assert_eq!(AppVersion::parse("0.11.0+test").unwrap(), AppVersion::parse("0.11.0").unwrap());
        for value in ["0.11.0-beta.01", "0.11.0-", "0.11", "0.011.0"] {
            assert!(AppVersion::parse(value).is_err());
        }
    }

    #[test]
    fn both_release_sources_apply_the_beta_channel_and_bind_the_full_version() {
        let platform = Platform::AndroidArm64;
        let current = AppVersion::parse("0.11.0-beta.2").unwrap();
        let versions = ["0.11.0-beta.10", "0.11.0", "0.12.0-beta.1", "0.11.0-beta.1"];
        for (index, version) in versions.into_iter().enumerate() {
            let tag = format!("v{version}");
            let name = platform.name(version);
            let sha = "a".repeat(64);
            let make = |host: &str, draft: bool, prerelease: bool| serde_json::json!({
                "tag_name": tag, "body":"Notes", "draft":draft, "prerelease":prerelease,
                "assets": [{"id":42, "name":name, "size":100, "digest":format!("sha256:{sha}"),
                    "browser_download_url":format!("https://{host}{RELEASE_DOWNLOAD_PREFIX}{tag}/{name}")}]
            });
            let prerelease = index != 1;
            let manifest = || GiteeManifest {
                version: version.into(), tag: tag.clone(), macos_signature: None,
                asset: ManifestAsset { name: name.clone(), size: 100, sha256: sha.clone() },
            };
            for (draft, marked_beta, include_beta) in [
                (false, prerelease, false), (false, prerelease, true),
                (true, prerelease, true), (false, false, false),
            ] {
                let expected = !draft && index != 3 && (include_beta || !prerelease);
                let github = release_from_github_channel(
                    serde_json::from_value(make("github.com", draft, marked_beta)).unwrap(),
                    &current, platform, include_beta).unwrap();
                let gitee = release_from_gitee_channel(
                    serde_json::from_value(make("gitee.com", draft, marked_beta)).unwrap(),
                    manifest(), &current, platform, include_beta).unwrap();
                assert_eq!(github.as_ref().map(|r| r.version.as_str()), expected.then_some(version));
                assert_eq!(gitee.as_ref().map(|r| r.version.as_str()), expected.then_some(version));
            }
        }
        let input = ["v0.12.0-beta.9", "v0.11.0", "v0.12.0-beta.10", "not-semver"];
        let ranked = newer_releases(input.to_vec(), &current, |tag| eligible_version(tag, false, false, true));
        assert_eq!(ranked, ["v0.12.0-beta.10", "v0.12.0-beta.9", "v0.11.0"]);
    }

    #[test]
    fn ios_selects_exact_release_asset_and_verifies_github_download() {
        use sha2::{Digest, Sha256};
        let bytes = b"fixture IPA bytes";
        let sha256 = format!("{:x}", Sha256::digest(bytes));
        let version = "0.10.0";
        let name = Platform::IosArm64.name(version);
        let mut metadata = serde_json::json!({
            "tag_name": "v0.10.0", "body": "Release notes", "draft": false, "prerelease": false,
            "assets": [{"id": 71, "name": Platform::AndroidArm64.name(version), "size": 123,
                "browser_download_url": "https://github.com/TortoTech/torto/releases/download/v0.10.0/Torto-0.10.0-android-arm64-v8a.apk"}]
        });
        let check = |value: &serde_json::Value, current| {
            release_from_github_platform(serde_json::from_value(value.clone()).unwrap(), current, Platform::IosArm64)
        };
        assert!(check(&metadata, "0.9.0").unwrap().is_none());
        metadata["assets"].as_array_mut().unwrap().push(serde_json::json!({
            "id": 72, "name": name, "size": bytes.len(), "digest": format!("sha256:{sha256}"),
            "browser_download_url": format!("https://github.com{RELEASE_DOWNLOAD_PREFIX}v{version}/{name}")
        }));
        assert!(check(&metadata, version).unwrap().is_none());
        let release = check(&metadata, "0.9.0").unwrap().unwrap();
        assert_eq!(release.asset.name, name);
        assert_eq!(release.asset.github_asset_id, Some(72));
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut attempts = Vec::new();
        let downloaded = runtime.block_on(download_with_fallback(&release.asset, |url| {
            attempts.push(url);
            std::future::ready(if attempts.len() == 1 { Ok(vec![0; bytes.len()]) } else { Ok(bytes.to_vec()) })
        })).unwrap();
        assert_eq!(downloaded, bytes);
        assert_eq!(attempts, [github::TORTO.asset_url(72), release.asset.url.clone()]);
        let mut attempts = 0;
        assert!(runtime.block_on(download_with_fallback(&release.asset, |_| {
            attempts += 1;
            std::future::ready(Ok(vec![0; bytes.len()]))
        })).is_err());
        assert_eq!(attempts, 2);
        metadata["assets"][1]["digest"] = serde_json::Value::Null;
        assert!(check(&metadata, "0.9.0").is_err());
    }
    #[test]
    fn android_releases_require_the_exact_abi_name_and_digest() {
        let json = serde_json::json!({"tag_name":"v0.10.0","body":"notes","draft":false,"prerelease":false,"assets":[{"id":72,"name":"Torto-0.10.0-android-arm64-v8a.apk","size":100,"digest":format!("sha256:{}","a".repeat(64)),"browser_download_url":"https://github.com/TortoTech/torto/releases/download/v0.10.0/Torto-0.10.0-android-arm64-v8a.apk"}]});
        let release = release_from_github_platform(
            serde_json::from_value(json.clone()).unwrap(),
            "0.9.0",
            Platform::AndroidArm64,
        )
        .unwrap()
        .unwrap();
        assert_eq!(release.asset.github_asset_id, Some(72));
        assert!(validate_asset(&release.asset).is_ok());
        assert!(
            release_from_github_platform(
                serde_json::from_value(json.clone()).unwrap(),
                "0.9.0",
                Platform::AndroidX64
            )
            .unwrap()
            .is_none()
        );
        let mut invalid = json;
        invalid["assets"][0]["digest"] = serde_json::Value::Null;
        assert!(
            release_from_github_platform(
                serde_json::from_value(invalid).unwrap(),
                "0.9.0",
                Platform::AndroidArm64
            )
            .is_err()
        );
        let mut bad = release.asset;
        bad.name = "../malware.apk".into();
        assert!(validate_asset(&bad).is_err());
    }
    #[test]
    fn android_gitee_manifest_is_distinct_from_the_windows_marker() {
        assert_eq!(
            Platform::AndroidArm64.manifest(),
            Some("torto-android-update.json")
        );
        assert_eq!(Platform::AndroidX64.manifest(), Some("torto-android-x86_64-update.json"));
        let markers: std::collections::HashSet<_> = Platform::ALL.iter().filter_map(|p| p.manifest()).collect();
        assert_eq!(markers.len(), Platform::ALL.iter().filter(|p| !p.is_linux()).count());
        let r=GiteeRelease{draft:false,tag_name:"v0.10.0".into(),body:None,prerelease:false,assets:vec![GiteeAsset{name:"Torto-0.10.0-android-arm64-v8a.apk".into(),browser_download_url:"https://gitee.com/TortoTech/torto/releases/download/v0.10.0/Torto-0.10.0-android-arm64-v8a.apk".into()}]};
        let m = GiteeManifest {
            version: "0.10.0".into(),
            tag: "v0.10.0".into(),
            macos_signature: None,
            asset: ManifestAsset {
                name: "Torto-0.10.0-android-arm64-v8a.apk".into(),
                sha256: "a".repeat(64),
                size: 100,
            },
        };
        assert!(
            release_from_gitee_platform(r, m, "0.9.0", Platform::AndroidArm64)
                .unwrap()
                .is_some()
        );
    }
}

#[cfg(test)]
mod linux_tests {
    use super::*;

    fn release(version: &str) -> GitHubRelease {
        let mut assets = Vec::new();
        for arch in ["amd64", "arm64"] {
            for ext in ["deb", "rpm", "AppImage", "flatpak", "tar.gz"] {
                let name = format!("Torto-{version}-linux-{arch}.{ext}");
                assets.push(GitHubAsset {
                    id: assets.len() as u64 + 1,
                    browser_download_url: format!(
                        "https://github.com/TortoTech/torto/releases/download/v{version}/{name}"
                    ),
                    name,
                    digest: Some(format!("sha256:{}", "a".repeat(64))),
                    size: 1024,
                });
            }
        }
        GitHubRelease {
            tag_name: format!("v{version}"),
            body: None,
            draft: false,
            prerelease: version.contains('-'),
            assets,
        }
    }

    #[test]
    fn selects_the_same_package_format_and_architecture_on_both_channels() {
        let current = AppVersion::parse("0.12.0-beta.1").unwrap();
        let mut ids = std::collections::HashSet::new();
        for platform in Platform::ALL.into_iter().filter(|p| p.is_linux()) {
            assert!(platform.manifest().is_none());
            let choose = |version, beta| {
                release_from_github_channel(release(version), &current, platform, beta).unwrap()
            };
            assert!(choose("0.12.0-beta.1", true).is_none());
            assert!(choose("0.12.0-beta.2", false).is_none());
            assert!(choose("0.12.0-beta.2", true).is_some());
            let stable = choose("0.12.0", false).unwrap();
            assert_eq!(Some(&stable), choose("0.12.0", true).as_ref());
            assert!(ids.insert(stable.asset.github_asset_id.unwrap()));
        }
        assert_eq!(ids.len(), 10);
    }

    #[test]
    fn missing_linux_build_does_not_select_other_formats_or_contact_the_mirror() {
        let platform = Platform::LinuxX64(LinuxPackage::Deb);
        let mut partial = release("0.12.0");
        partial.assets.remove(0);
        assert!(release_from_github_platform(partial, "0.11.1", platform).unwrap().is_none());
        let mut asset = release_from_github_platform(release("0.12.0"), "0.11.1", platform)
            .unwrap().unwrap().asset;
        let mut urls = vec![];
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let result = runtime.block_on(download_with_fallback(&asset, |url| {
            urls.push(url);
            std::future::ready(Err("offline".to_owned()))
        }));
        assert!(result.is_err());
        assert_eq!(urls, [github::TORTO.asset_url(1), asset.url.clone()]);
        asset.github_asset_id = None;
        asset.url = asset.url.replace("github.com", "gitee.com");
        assert!(validate_asset(&asset).is_err());
    }
}
