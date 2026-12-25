//! The application's own update: ask the repository's latest release what version it holds, and fetch
//! its installer when asked.
//!
//! The check answers the version and the page to open; taking the update is still a step a person
//! takes, but it is now the app fetching the installer rather than a browser - the release's own page
//! and GitHub's download hosts are both slow or unreachable from this country, so the download goes
//! through a public mirror of GitHub's release files ([`MIRRORS`]) and lands in `updates` beside the
//! executable, from which the silent install runs it.
//!
//! Nothing here replaces the running program by itself: `bundle.createUpdaterArtifacts` stays false
//! and `plugins.updater` stays empty, so the tauri updater plugin is not part of this - it needs a
//! signing key this project does not have. The installer is not run either: Windows refuses to raise a
//! UAC prompt from a process that has already been lowered to the user's integrity level, so a
//! self-spawned installer would ask for consent it cannot show. Clicking the downloaded file is the
//! one step the person takes.
//!
//! The read happens here rather than in the webview for two reasons that are not stylistic: the
//! window's CSP has no `api.github.com` in `connect-src`, so a `fetch` from the page is refused
//! before it leaves; and the anonymous read quota is sixty an hour per address, which the logged-in
//! `gh` does not spend. So the logged-in `gh` is asked first and the plain API is the fallback, the
//! same order `agent_versions.rs` uses for the same reasons.
//!
//! Nothing here decides whether an update is *wanted*: a release is reported when it is newer than
//! the running version, and `has_update` is false otherwise. A release older than the running build
//! (a local build ahead of the tag) is not an error and must not read as one.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::modules::github::releases::{
    download_temp, finish_download, safe_file_name, should_report,
};

/// The repository whose releases are this application's releases.
const REPO: &str = "Zomcxj/Verta";

/// A release document is a few kilobytes, and a body past this is not one this build understands.
const MAX_BYTES: usize = 1024 * 1024;

/// The API read is a few kilobytes of JSON; a slow one must not hold the About page.
const READ_TIMEOUT_SECS: u64 = 15;

/// A proxy that accepts a connection and then says nothing is caught here rather than at the read's
/// own timeout, so the read without it is tried while the person is still looking at the page.
const CONNECT_TIMEOUT_SECS: u64 = 5;

/// Where the installer is fetched from, in order.
///
/// Each entry is prepended to the release asset's own GitHub URL (`<mirror>/https://github.com/...`),
/// which is how these public mirrors are used. They are community-run and their domains come and go,
/// so the list is tried front to back and the last entry is no mirror at all: GitHub itself is still
/// the one address nobody can take down. `ghproxy.link` is not here because it answers with a
/// redirect the machine behind a slow route stalls on (measured 2026-12-21: four kilobytes of an HTML
/// error page where `gh-proxy.com` answered the file itself).
const MIRRORS: [&str; 3] = ["https://gh-proxy.com/", "https://ghfast.top/", ""];

/// The whole transfer, and how long without a new chunk counts as stalled. A mirror that hangs on a
/// connection it accepted must give up in favour of the next one while someone is waiting.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const DOWNLOAD_STALL: Duration = Duration::from_secs(30);

/// The event carrying download progress; the dialog matches on `id` the way the releases panel does.
pub const UPDATE_PROGRESS_EVENT: &str = "verta://update-download";

/// What the About page shows after a check.
///
/// `latest_version` is `None` when the repository has no published release at all, which is a fact
/// worth saying plainly: a repository with nothing to download is not "up to date", and it is not a
/// failed check either.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    pub latest_version: Option<String>,
    pub current_version: String,
    pub has_update: bool,
    /// The release's own page, for the download. Empty when there is no release.
    pub release_url: String,
    /// The release notes, as the dialog shows them. Empty when there is no release or no notes.
    pub body: String,
}

/// Compares versions field by field, numerically, ignoring a leading `v`.
///
/// `None` when either side has a field that is not a number: a prerelease suffix or a hand-written
/// tag makes the order undecidable, and reporting a false update is worse than missing a real one.
/// A shorter version is zero-padded, so `1.0` and `1.0.0` are the same version.
fn compare(current: &str, latest: &str) -> Option<std::cmp::Ordering> {
    fn fields(value: &str) -> Option<Vec<u64>> {
        value
            .trim()
            .trim_start_matches('v')
            .split('.')
            .map(|part| part.trim().parse::<u64>().ok())
            .collect()
    }
    let (current, latest) = (fields(current)?, fields(latest)?);
    let width = current.len().max(latest.len());
    for index in 0..width {
        let left = current.get(index).copied().unwrap_or(0);
        let right = latest.get(index).copied().unwrap_or(0);
        match left.cmp(&right) {
            std::cmp::Ordering::Equal => {}
            other => return Some(other),
        }
    }
    Some(std::cmp::Ordering::Equal)
}

/// Whether `latest` is a version after `current`. Unparsable versions are never "newer".
fn is_newer(current: &str, latest: &str) -> bool {
    compare(current, latest) == Some(std::cmp::Ordering::Less)
}

/// One downloadable file of a release, as the API names it.
#[derive(Debug, Clone, PartialEq)]
struct Asset {
    /// GitHub's own address for the file. A mirror's prefix goes in front of this.
    url: String,
    /// The name the file is saved under. Empty when the document named it with a path.
    name: String,
    /// What GitHub says the size is; 0 when it did not say, and then only the download itself can
    /// tell whether it arrived whole.
    size: u64,
}

/// The fields this build reads out of a release document.
#[derive(Debug, Clone, PartialEq)]
struct Release {
    /// Already stripped of its `v`.
    version: String,
    url: String,
    assets: Vec<Asset>,
    /// The release notes as written on GitHub (markdown). Empty when the release has none.
    body: String,
}

/// Reads `tag_name`, `html_url`, the notes and the asset list out of GitHub's release JSON.
///
/// Only the `tag_name` is required: a document without `html_url` is a release with no page to send
/// anyone to, which still answers "there is a newer version" - the caller decides what to do with an
/// empty URL rather than this refusing the whole read. An asset with no `browser_download_url` cannot
/// be fetched and is dropped here, so a release whose assets are all indistinguishable reports "no
/// installer" once rather than trying each of them.
fn parse_release(body: &str) -> Option<Release> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let tag = value.get("tag_name")?.as_str()?.trim();
    if tag.is_empty() {
        return None;
    }
    let url = value
        .get("html_url")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let assets = value
        .get("assets")
        .and_then(|value| value.as_array())
        .map(|assets| assets.iter().filter_map(parse_asset).collect())
        .unwrap_or_default();
    let body = value
        .get("body")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    Some(Release {
        version: tag.trim_start_matches('v').to_string(),
        url,
        assets,
        body,
    })
}

fn parse_asset(value: &serde_json::Value) -> Option<Asset> {
    let url = value.get("browser_download_url")?.as_str()?.trim();
    if url.is_empty() {
        return None;
    }
    Some(Asset {
        url: url.to_string(),
        name: value
            .get("name")
            .and_then(|name| name.as_str())
            .unwrap_or_default()
            .to_string(),
        size: value.get("size").and_then(|size| size.as_u64()).unwrap_or(0),
    })
}

/// What went wrong, in the two kinds the caller has to tell apart.
#[derive(Debug, Clone, PartialEq)]
enum Unread {
    /// The request never reached the host: no network, a proxy that answers nothing, a refused
    /// connection. Trying again later is the right advice.
    Transport(String),
    /// The host answered, and the answer was not a release document this build can read.
    Answered(String),
    /// The host answered, and the answer was "there is no such release". A repository with nothing
    /// published is not a failure: it is a fact the page can state, and calling it one sends people
    /// looking for a broken connection that is not broken.
    NoRelease,
}

impl Unread {
    fn message(self) -> String {
        match self {
            Unread::Transport(message) | Unread::Answered(message) => message,
            Unread::NoRelease => String::new(),
        }
    }
}

/// Two clients, so a proxy that cannot carry the request does not become "GitHub is unreachable".
///
/// The same arrangement as `agent_versions.rs`: the system's proxy is honoured because that is what
/// a machine behind one needs, and a read that could not be *sent* is retried once without it. A
/// host that answered badly is not retried - it would answer badly again.
struct Http {
    proxied: reqwest::Client,
    direct: reqwest::Client,
}

impl Http {
    fn build() -> Result<Http, String> {
        // reqwest here has no bundled TLS provider, so a client built without one fails, and the
        // failure would read as "GitHub said nothing".
        crate::modules::tls::ensure_crypto_provider();
        let client = |skip_proxy: bool| {
            let mut builder = reqwest::Client::builder()
                // GitHub answers 403 to a request with no user agent ("forbidden by administrative
                // rules"), which is how a bare read of its API fails.
                .user_agent(concat!("Verta/", env!("CARGO_PKG_VERSION")))
                .redirect(reqwest::redirect::Policy::limited(5))
                .timeout(Duration::from_secs(READ_TIMEOUT_SECS))
                .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS));
            if skip_proxy {
                builder = builder.no_proxy();
            }
            builder
                .build()
                .map_err(|error| format!("创建 HTTP 客户端失败：{error}"))
        };
        Ok(Http {
            proxied: client(false)?,
            direct: client(true)?,
        })
    }

    /// One GET, read to a capped body.
    async fn get(&self, url: &str) -> Result<String, Unread> {
        match self.get_with(&self.proxied, url).await {
            Ok(body) => Ok(body),
            // A host that answered is not retried: it would answer the same way again. "No such
            // release" is one of those answers.
            Err(Unread::Answered(message)) => Err(Unread::Answered(message)),
            Err(Unread::NoRelease) => Err(Unread::NoRelease),
            Err(Unread::Transport(proxied)) => match self.get_with(&self.direct, url).await {
                Ok(body) => Ok(body),
                // The proxy's failure is the one reported: it is the path this machine is
                // configured to take, so it is the one a person can do something about.
                Err(_) => Err(Unread::Transport(proxied)),
            },
        }
    }

    async fn get_with(&self, client: &reqwest::Client, url: &str) -> Result<String, Unread> {
        let response = client
            .get(url)
            .header("accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|error| Unread::Transport(format!("请求 GitHub 失败：{error}")))?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            // A 403 or a 429 on this API is almost always the anonymous read quota, and the message
            // has to say so: "HTTP 403" alone sends people looking for a repository permission that
            // is not the problem. The logged-in `gh` read does not spend that quota.
            let message = match status {
                403 | 429 => format!(
                    "GitHub 拒绝读取（HTTP {status}）：多为匿名读取的配额用完，未登录时每小时 60 次；稍后再试，或在「GitHub」页登录 gh 后用它的配额"
                ),
                404 => return Err(Unread::NoRelease),
                _ => format!("查询最新版本失败：HTTP {status}"),
            };
            return Err(Unread::Answered(message));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_BYTES as u64)
        {
            return Err(Unread::Answered("最新版本的响应过大".to_string()));
        }
        let body = response
            .bytes()
            .await
            .map_err(|error| Unread::Transport(format!("读取最新版本的响应失败：{error}")))?;
        if body.len() > MAX_BYTES {
            return Err(Unread::Answered("最新版本的响应过大".to_string()));
        }
        String::from_utf8(body.to_vec())
            .map_err(|_| Unread::Answered("最新版本的响应不是文本".to_string()))
    }

    /// Writes one file from `url` into `dir` under `name`.
    ///
    /// The temporary file and the completeness check are the releases panel's (`github::releases`), for
    /// the same reasons: one temporary file per download rather than per name, and a file replaced under
    /// its real name only once it arrived whole.
    async fn download(
        &self,
        url: &str,
        dir: &Path,
        name: &str,
        size: u64,
        emit: &impl Fn(u64, u64),
    ) -> Result<(), String> {
        let mut response = self
            .proxied
            .get(url)
            .send()
            .await
            .map_err(|error| format!("请求失败：{error}"))?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }
        // GitHub's own size for the asset, so a mirror that answers with its error page - served as 200,
        // which is what an unknown path on one of them gets - fails the check at the end rather than
        // replacing a good installer with four kilobytes of HTML.
        let expected = if size > 0 {
            size
        } else {
            response.content_length().unwrap_or(0)
        };
        let temp = download_temp(dir, name)
            .map_err(|error| format!("无法在保存目录里创建临时文件：{error}"))?;
        let mut temp = temp;
        let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
        let mut written = 0u64;
        let mut last_reported = 0u64;
        let mut last_reported_at = Instant::now();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("下载超时（{} 分钟）", DOWNLOAD_TIMEOUT.as_secs() / 60));
            }
            let chunk = match tokio::time::timeout(left.min(DOWNLOAD_STALL), response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => break,
                Ok(Err(error)) => return Err(format!("读取下载数据失败：{error}")),
                // The wait that ran out is the shorter of what is left and the stall limit, so the
                // deadline is reached exactly when nothing is left to wait.
                Err(_) if deadline.saturating_duration_since(Instant::now()).is_zero() => {
                    return Err(format!("下载超时（{} 分钟）", DOWNLOAD_TIMEOUT.as_secs() / 60));
                }
                Err(_) => {
                    return Err(format!(
                        "下载停滞（{} 秒内没有收到数据）",
                        DOWNLOAD_STALL.as_secs()
                    ));
                }
            };
            if chunk.is_empty() {
                continue;
            }
            temp.as_file_mut()
                .write_all(&chunk)
                .map_err(|error| format!("写入失败：{error}"))?;
            written += chunk.len() as u64;
            let now = Instant::now();
            if should_report(last_reported, written, now - last_reported_at) {
                emit(written, expected);
                last_reported = written;
                last_reported_at = now;
            }
        }
        if expected > 0 && written != expected {
            return Err(format!(
                "下载不完整：收到 {written} 字节，文件大小是 {expected} 字节"
            ));
        }
        let dest = dir.join(name);
        finish_download(temp.into_temp_path(), &dest, true)
            .map_err(|error| format!("写入 {} 失败：{error}", dest.display()))?;
        emit(written, expected);
        Ok(())
    }
}

/// The logged-in `gh`'s answer, or `None` when there is no gh, nobody is logged in, or it refused.
///
/// `None` is not an error here: the caller reads the plain API next, and the only thing worth
/// reporting is that both failed.
async fn gh_release() -> Option<Release> {
    let path = format!("repos/{REPO}/releases/latest");
    let text = crate::modules::fs::blocking(move || {
        let args = [
            "api",
            path.as_str(),
            "-H",
            "Accept: application/vnd.github+json",
        ];
        match crate::modules::github::gh::run(&args, READ_TIMEOUT_SECS) {
            Ok(output) if output.is_ok() => Ok(output.stdout),
            Ok(_) | Err(_) => Err(String::new()),
        }
    })
    .await
    .ok()?;
    (!text.trim().is_empty())
        .then(|| parse_release(&text))
        .flatten()
}

/// The latest published release, by whichever route answers. `None` when the repository has none.
async fn latest_release() -> Result<Option<Release>, String> {
    if let Some(release) = gh_release().await {
        return Ok(Some(release));
    }
    let http = Http::build()?;
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let body = match http.get(&url).await {
        Ok(body) => body,
        Err(Unread::NoRelease) => return Ok(None),
        Err(other) => return Err(other.message()),
    };
    parse_release(&body)
        .map(Some)
        .ok_or_else(|| "最新版本的响应里没有版本号".to_string())
}

/// Picks the installer out of a release: the one file whose name ends in `-setup.exe`.
///
/// The bundle configuration produces exactly one file per release, but the release also carries
/// whatever CI uploads beside it, and a person should not have to choose. A release with nothing
/// matching is `None`, which the page states rather than downloading the wrong thing.
fn installer_of(release: &Release) -> Option<Asset> {
    release
        .assets
        .iter()
        .find(|asset| {
            let name = asset.name.to_ascii_lowercase();
            name.ends_with("-setup.exe") && asset.name.trim() == asset.name
        })
        .cloned()
}

/// A mirror's address for a GitHub file: the mirror's prefix in front of the whole URL.
fn mirrored(mirror: &str, url: &str) -> String {
    format!("{mirror}{url}")
}

/// Progress of one update download, as the dialog reads it. `total` is 0 when the server did not say
/// how large the file is, and the bar is then indeterminate.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub id: String,
    pub written: u64,
    pub total: u64,
}

/// Where a download ended: the installer's path, and which mirror it came from.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownload {
    pub path: String,
    pub version: String,
    /// The first mirror that answered, named for a log line rather than a claim.
    pub mirror: String,
}

/// Fetches the installer of `version`'s release into the app's own `updates` folder, through the
/// mirrors in order.
#[tauri::command]
pub async fn app_update_download(
    app: AppHandle,
    id: String,
    version: String,
) -> Result<UpdateDownload, String> {
    let id = id.trim().to_string();
    if id.is_empty() {
        return Err("下载标识是空的".to_string());
    }
    let dir = updates_dir()?;
    let check = app_update_check(app.clone()).await?;
    let Some(latest) = check.latest_version.as_deref() else {
        return Err("这个仓库还没有发布任何 Release".to_string());
    };
    // The dialog's version came from the check; expecting it here keeps a stale dialog from fetching a
    // release nobody asked for.
    if latest != version.trim_start_matches('v') {
        return Err(format!(
            "最新版本是 v{latest}，不是 v{}；重新检查一次再下载",
            version.trim_start_matches('v')
        ));
    }
    let release = latest_release()
        .await?
        .ok_or_else(|| "这个仓库还没有发布任何 Release".to_string())?;
    let asset = installer_of(&release)
        .ok_or_else(|| format!("v{} 的 Release 里没有安装包", release.version))?;
    let name = safe_file_name(&asset.name)?;

    let http = Http::build()?;
    let mut failures = Vec::new();
    for mirror in MIRRORS {
        match http
            .download(&mirrored(mirror, &asset.url), &dir, &name, asset.size, &|written, total| {
                emit_progress(&app, &id, written, total)
            })
            .await
        {
            Ok(()) => {
                let path = dir.join(&name);
                return Ok(UpdateDownload {
                    path: path.to_string_lossy().to_string(),
                    version: release.version,
                    mirror: mirror.trim_end_matches('/').to_string(),
                });
            }
            Err(error) => failures.push(format!(
                "{}：{error}",
                if mirror.is_empty() { "GitHub" } else { mirror }
            )),
        }
    }
    Err(format!(
        "每一个下载源都没有成功\n{}",
        failures.join("\n")
    ))
}

/// Installs an installer that was already downloaded, silently, into the directory this app runs from.
///
/// The path has to be **the** installer this command wrote: `<download dir>/<the release's asset
/// name>`, as the check reads that name back from the release. A command that ran any executable a
/// page asked for would be a way to run a program from the webview, and the webview is where content
/// an agent produced ends up.
///
/// `/S` is NSIS's silent mode and `/D=` its install directory: the app's own directory, which is
/// where the running build was installed, so the update lands in the same place. `/D=` has to be the
/// last argument and unquoted (`raw_arg`), which is why this does not go through a shell. The app
/// then quits, because the installer cannot replace a running executable; `NSIS_HOOK_POSTINSTALL`
/// starts the new build again once the files are in place.
#[tauri::command]
pub async fn app_update_install(
    app: AppHandle,
    path: String,
    version: String,
) -> Result<(), String> {
    let release = latest_release()
        .await?
        .ok_or_else(|| "这个仓库还没有发布任何 Release".to_string())?;
    let asset = installer_of(&release)
        .ok_or_else(|| format!("v{} 的 Release 里没有安装包", release.version))?;
    if release.version != version.trim_start_matches('v') {
        return Err(format!(
            "最新版本是 v{}，不是 v{}",
            release.version,
            version.trim_start_matches('v')
        ));
    }
    let path = PathBuf::from(path.trim());
    if !path.is_file() || path.file_name() != Some(std::ffi::OsStr::new(&asset.name)) {
        return Err(format!(
            "不是安装包，拒绝运行：{}",
            path.to_string_lossy()
        ));
    }
    let dir = install_dir()?;
    spawn_silent_installer(&path, &dir)?;
    // The reply goes out first: the window says it is installing, and only then does this process
    // step out of the installer's way.
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        handle.exit(0);
    });
    Ok(())
}

/// Where the downloaded installers go: `updates` inside the app's own directory, next to the
/// executable (the same folder `notes` and `licenses` live in), created when it is missing.
///
/// Its own place rather than the user's Downloads folder: these files are the app's, they are only
/// ever read back by `app_update_install`, and a seven-megabyte installer left in Downloads is one a
/// person has to recognise and delete themselves. A replaced version's installer is overwritten by
/// the next download, since the name carries the version.
fn updates_dir() -> Result<PathBuf, String> {
    let dir = install_dir()?.join("updates");
    std::fs::create_dir_all(&dir).map_err(|error| format!("无法创建更新目录：{error}"))?;
    Ok(dir)
}

/// Where this app is installed: the directory the running executable sits in.
fn install_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| format!("找不到当前程序的位置：{error}"))?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("当前程序没有所在目录：{}", exe.display()))
}

/// Runs the installer with `/S` into `dir`, detached from this process.
fn spawn_silent_installer(path: &Path, dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        let mut command = std::process::Command::new(path);
        command
            .arg("/S")
            // `/D=` takes the rest of the command line verbatim, quotes included, so it is appended
            // as raw text: a directory with a space in it would otherwise arrive quoted and be read
            // as part of the path.
            .raw_arg(format!("/D={}", dir.display()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("启动安装程序失败：{error}"))
    }
    #[cfg(not(windows))]
    {
        let _ = (path, dir);
        Err("自动安装只支持 Windows；请到 Release 页面下载安装包".to_string())
    }
}

/// A progress event nobody is listening to must not fail the download.
fn emit_progress(app: &AppHandle, id: &str, written: u64, total: u64) {
    let _ = app.emit(
        UPDATE_PROGRESS_EVENT,
        UpdateProgress {
            id: id.to_string(),
            written,
            total,
        },
    );
}

/// Asks what the newest published release is and whether it is newer than this build.
///
/// `async` is not decoration: the body is network I/O, and a synchronous tauri command runs on the
/// webview's IPC thread, so an unreachable GitHub would freeze the window for the whole timeout.
///
/// A repository with no published release is `Ok` with `latest_version: None`: nothing failed, and
/// the page says so in those words rather than above a "check failed" button.
#[tauri::command]

pub async fn app_update_check(app: tauri::AppHandle) -> Result<UpdateCheck, String> {
    let current_version = app.package_info().version.to_string();
    let Some(release) = latest_release().await? else {
        return Ok(UpdateCheck {
            latest_version: None,
            current_version,
            has_update: false,
            release_url: String::new(),
            body: String::new(),
        });
    };
    let has_update = is_newer(&current_version, &release.version);
    Ok(UpdateCheck {
        latest_version: Some(release.version),
        current_version,
        has_update,
        release_url: release.url,
        body: release.body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_field_by_field_as_numbers() {
        assert!(is_newer("1.0.0", "1.0.1"));
        assert!(
            is_newer("1.0.9", "1.0.10"),
            "10 comes after 9, not before it"
        );
        assert!(is_newer("1.9.0", "1.10.0"));
        assert!(is_newer("1.0.0", "2.0.0"));
        assert!(!is_newer("1.0.1", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0"));
    }

    #[test]
    fn a_leading_v_and_a_short_version_are_the_same_version() {
        assert!(is_newer("1.0.0", "v1.0.1"));
        assert!(!is_newer("1.0.0", "v1.0.0"));
        assert!(!is_newer("1.0", "1.0.0"), "1.0 and 1.0.0 are one version");
        assert!(is_newer("1.0", "1.0.1"));
    }

    #[test]
    fn a_version_that_cannot_be_ordered_is_never_an_update() {
        // A prerelease tag is not a number, and reporting a false update is worse than missing one.
        assert!(!is_newer("1.0.0", "1.1.0-beta.1"));
        assert!(!is_newer("nightly", "1.0.0"));
        assert!(!is_newer("1.0.0", ""));
    }

    #[test]
    fn a_release_document_yields_its_tag_and_page() {
        let body = r#"{"tag_name":"v1.0.1","html_url":"https://github.com/Zomcxj/Verta/releases/tag/v1.0.1","body":"notes"}"#;
        assert_eq!(
            parse_release(body),
            Some(Release {
                version: "1.0.1".to_string(),
                url: "https://github.com/Zomcxj/Verta/releases/tag/v1.0.1".to_string(),
                assets: Vec::new(),
                body: "notes".to_string(),
            })
        );
    }

    #[test]
    fn a_release_without_a_page_still_reports_its_version() {
        let body = r#"{"tag_name":"v2.0.0"}"#;
        assert_eq!(
            parse_release(body),
            Some(Release {
                version: "2.0.0".to_string(),
                url: String::new(),
                assets: Vec::new(),
                body: String::new(),
            })
        );
    }

    #[test]
    fn a_document_that_is_not_a_release_is_not_one() {
        assert_eq!(parse_release("not json"), None);
        assert_eq!(parse_release("{}"), None, "no tag_name, no release");
        assert_eq!(parse_release(r#"{"tag_name":""}"#), None);
        // A tag that is not a string cannot be compared to a version.
        assert_eq!(parse_release(r#"{"tag_name":1}"#), None);
    }

    #[test]
    fn a_release_older_than_the_running_build_is_not_an_update() {
        // A local build ahead of the last tag: the release is there, and it is not news.
        let release = parse_release(r#"{"tag_name":"v1.0.0"}"#).expect("parses");
        assert!(!is_newer("1.0.1", &release.version));
    }

    const RELEASE_WITH_ASSETS: &str = r#"{"tag_name":"v1.0.2","html_url":"https://github.com/Zomcxj/Verta/releases/tag/v1.0.2",
        "assets":[{"id":1,"name":"notes.txt","size":12,"browser_download_url":"https://github.com/Zomcxj/Verta/releases/download/v1.0.2/notes.txt"},
                  {"id":2,"name":"Verta_1.0.2_x64-setup.exe","size":7504195,"browser_download_url":"https://github.com/Zomcxj/Verta/releases/download/v1.0.2/Verta_1.0.2_x64-setup.exe"}]}"#;

    #[test]
    fn the_installer_is_the_setup_executable_beside_the_other_assets() {
        let release = parse_release(RELEASE_WITH_ASSETS).expect("parses");
        assert_eq!(release.assets.len(), 2, "both files are readable");
        let installer = installer_of(&release).expect("an installer");
        assert_eq!(installer.name, "Verta_1.0.2_x64-setup.exe");
        assert_eq!(installer.size, 7_504_195, "the size GitHub reports is kept");
        assert!(installer.url.ends_with("/Verta_1.0.2_x64-setup.exe"));
    }

    #[test]
    fn a_release_carries_its_notes() {
        let body = r#"{"tag_name":"v1.0.2","body":"Verta v1.0.2 — notes\n\n- one thing"}"#;
        let release = parse_release(body).expect("parses");
        assert_eq!(release.body, "Verta v1.0.2 — notes\n\n- one thing");
        // A release without notes is a release, not a broken document.
        let silent = parse_release(r#"{"tag_name":"v1.0.2"}"#).expect("parses");
        assert!(silent.body.is_empty());
    }

    #[test]
    fn a_release_with_no_setup_executable_has_no_installer() {
        let notes_only = parse_release(
            r#"{"tag_name":"v1.0.2","assets":[{"name":"notes.txt","browser_download_url":"https://example/notes.txt"}]}"#,
        )
        .expect("parses");
        assert_eq!(installer_of(&notes_only), None);
        // An asset GitHub gave no download address for cannot be fetched, so it is not one.
        let no_url = parse_release(
            r#"{"tag_name":"v1.0.2","assets":[{"name":"Verta_1.0.2_x64-setup.exe"}]}"#,
        )
        .expect("parses");
        assert!(no_url.assets.is_empty());
        // Nor is a name that could not be written into a directory as it stands.
        let padded = parse_release(
            r#"{"tag_name":"v1.0.2","assets":[{"name":" Verta_1.0.2_x64-setup.exe","browser_download_url":"https://example/a.exe"}]}"#,
        )
        .expect("parses");
        assert_eq!(installer_of(&padded), None);
    }

    #[test]
    fn a_mirror_address_is_its_prefix_in_front_of_the_whole_github_url() {
        let url = "https://github.com/Zomcxj/Verta/releases/download/v1.0.2/Verta_1.0.2_x64-setup.exe";
        assert_eq!(
            mirrored("https://gh-proxy.com/", url),
            format!("https://gh-proxy.com/{url}")
        );
        // The last entry is no mirror: GitHub's own address, unchanged.
        assert_eq!(mirrored("", url), url);
    }
}

#[cfg(test)]
mod live_probe {
    //! A read of the real API, kept out of the normal run: it needs a network and it spends one of
    //! GitHub's anonymous reads. Run it with `cargo test --lib live_probe -- --ignored --nocapture`
    //! when the question is "does this machine reach GitHub at all", which is the first thing to
    //! ask when a person reports that the check does not work.
    use super::*;

    #[test]
    #[ignore = "reads the real GitHub API; run with --ignored"]
    fn this_machine_can_read_a_release() {
        // A repository that does have a published release, so the read and the parse are both
        // exercised. The Verta repository itself has none yet, and its answer is asserted below.
        let http = Http::build().expect("an HTTP client");
        let body = tauri::async_runtime::block_on(
            http.get("https://api.github.com/repos/Zomcxj/MemoPaws/releases/latest"),
        )
        .expect("a published release must be readable");
        let release = parse_release(&body).expect("a published release must parse");
        println!("read {} at {}", release.version, release.url);
        assert!(!release.version.is_empty());
        assert!(release.url.starts_with("https://github.com/"));

        // Whatever the answer is for Verta's own repository, it must be a release or a sentence -
        // never a panic, and never an empty success.
        match tauri::async_runtime::block_on(latest_release()) {
            Ok(Some(release)) => println!("Verta: {}", release.version),
            Ok(None) => println!("Verta: no release published"),
            Err(message) => {
                println!("Verta: {message}");
                assert!(!message.trim().is_empty());
            }
        }
    }

    /// The real installer, fetched the way the dialog fetches it: the release's own asset list, the
    /// mirrors in order, the size check, and the file left in a temporary directory.
    ///
    /// Nothing is run: the silent installer is the one step this does not take, so a test never
    /// touches an installation. It writes seven megabytes, which is the price of the only test that
    /// says the mirrors and the download loop actually work together.
    #[test]
    #[ignore = "downloads the real installer; run with --ignored --nocapture"]
    fn the_installer_downloads_through_a_mirror() {
        let release = tauri::async_runtime::block_on(latest_release())
            .expect("the latest release must be readable")
            .expect("Verta has a published release");
        let asset = installer_of(&release).expect("the release has an installer");
        println!("v{} installer: {} ({} bytes)", release.version, asset.name, asset.size);

        let dir = tempfile::tempdir().expect("a temporary directory");
        let http = Http::build().expect("an HTTP client");
        let mut failures = Vec::new();
        let mut winner = None;
        for mirror in MIRRORS {
            let url = mirrored(mirror, &asset.url);
            let outcome = tauri::async_runtime::block_on(http.download(
                &url,
                dir.path(),
                &asset.name,
                asset.size,
                &|written, total| {
                    if written == total || written % (1024 * 1024) < 65536 {
                        println!("  {mirror}: {written} / {total}");
                    }
                },
            ));
            match outcome {
                Ok(()) => {
                    winner = Some(mirror);
                    break;
                }
                Err(error) => {
                    println!("  {mirror}: {error}");
                    failures.push(format!("{mirror}: {error}"));
                }
            }
        }
        let mirror = winner.unwrap_or_else(|| panic!("no mirror answered:\n{}", failures.join("\n")));
        println!("answered by {:?}", mirror);

        let file = dir.path().join(&asset.name);
        let bytes = std::fs::read(&file).expect("the installer is on disk");
        assert_eq!(bytes.len() as u64, asset.size, "the file is the size GitHub reports");
        assert_eq!(&bytes[..2], b"MZ", "a Windows executable, not a mirror's error page");
    }
}
