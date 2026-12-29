//! Official D2RNav releases. Only trust file names we construct and checksums from the same tag.
use super::NavMode;
use crate::downloads::{self, Mirror, Payload};
use semver::Version;
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::{LazyLock, RwLock},
    time::{Duration, Instant},
};

const MODES: [&str; 5] = ["Full", "Map", "MapWalk", "Head", "Feet"];
const REPOS: [(&str, &str, &str); 2] = [
    (
        "github",
        "https://github.com/gjy991229/D2RNav",
        "https://api.github.com/repos/gjy991229/D2RNav/releases/latest",
    ),
    (
        "gitee",
        "https://gitee.com/garyi7e/D2RNav",
        "https://gitee.com/api/v5/repos/garyi7e/D2RNav/releases/latest",
    ),
];
#[derive(Clone, Deserialize)]
struct Package {
    sha256: String,
    size: u64,
}
#[derive(Clone, Deserialize)]
struct Release {
    version: String,
    packages: HashMap<String, Package>,
}
static CURRENT: LazyLock<RwLock<Release>> = LazyLock::new(|| {
    RwLock::new(
        serde_json::from_str(include_str!("../../../resources/d2rnav-v4.json"))
            .expect("bundled navigation catalog"),
    )
});
static LAST: tokio::sync::Mutex<Option<Instant>> = tokio::sync::Mutex::const_new(None);

impl Release {
    fn payload(&self, mode: &str) -> Payload {
        let p = &self.packages[mode];
        let v = &self.version;
        Payload {
            version: v.clone(),
            size: p.size,
            sha256: p.sha256.clone(),
            mirrors: REPOS
                .iter()
                .map(|(platform, repo, _)| Mirror {
                    platform: platform.to_string(),
                    url: format!("{repo}/releases/download/v{v}/D2RNav-{v}-zhCN-{mode}.zip"),
                })
                .collect(),
        }
    }
}

pub(super) fn payload(mode: &str) -> Payload {
    CURRENT.read().unwrap().payload(mode)
}
pub(crate) fn pinned(p: &Payload) -> bool {
    let release = CURRENT.read().unwrap();
    release.version == p.version
        && MODES.iter().any(|mode| {
            let a = release.payload(mode);
            a.sha256 == p.sha256 && a.size == p.size && a.mirrors == p.mirrors
        })
}
pub(crate) fn latest() -> String {
    CURRENT.read().unwrap().version.clone()
}
pub(super) fn installed(groups: &[super::GeneratorFeatureGroup]) -> Option<String> {
    groups.iter().find_map(|g| {
        NavMode::from_id(&g.id)?
            .version(&g.fingerprint)
            .map(str::to_owned)
    })
}
pub(super) fn outdated(groups: &[super::GeneratorFeatureGroup]) -> bool {
    installed(groups).is_some_and(|v| downloads::version_newer(&latest(), &v))
}

fn release(meta: &serde_json::Value, sums: &str) -> Option<Release> {
    let v = meta["tag_name"].as_str()?.strip_prefix('v')?;
    let parsed = Version::parse(v).ok()?;
    if parsed.major < 4
        || !parsed.pre.is_empty()
        || !parsed.build.is_empty()
        || meta["draft"] == true
        || meta["prerelease"] == true
    {
        return None;
    }
    let mut packages = HashMap::new();
    for mode in MODES {
        let file = format!("D2RNav-{v}-zhCN-{mode}.zip");
        let mut entries = sums.lines().filter_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            (parts.next()? == file && parts.next().is_none()).then_some(hash)
        });
        let hash = entries.next()?;
        if entries.next().is_some()
            || hash.len() != 64
            || !hash.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return None;
        }
        let asset = meta["assets"]
            .as_array()?
            .iter()
            .find(|a| a["name"] == file)?;
        // Gitee omits sizes. Enforce a hard transport limit and the release digest.
        let size = asset["size"].as_u64().unwrap_or(0);
        if size > 64 * 1024 * 1024 {
            return None;
        }
        packages.insert(
            mode.into(),
            Package {
                sha256: hash.to_ascii_lowercase(),
                size,
            },
        );
    }
    Some(Release {
        version: v.into(),
        packages,
    })
}
async fn read(client: &reqwest::Client, url: &str, limit: usize) -> Option<Vec<u8>> {
    let mut response = client.get(url).send().await.ok()?.error_for_status().ok()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > limit {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}
async fn fetch(index: usize) -> Option<Release> {
    let client = downloads::client().ok()?;
    let (_, repo, api) = REPOS[index];
    let meta: serde_json::Value =
        serde_json::from_slice(&read(&client, api, 512 * 1024).await?).ok()?;
    let tag = meta["tag_name"].as_str()?;
    let version = Version::parse(tag.strip_prefix('v')?).ok()?;
    if version.major < 4 || !version.pre.is_empty() || !version.build.is_empty() {
        return None;
    }
    let sums = read(
        &client,
        &format!("{repo}/releases/download/v{version}/SHA256SUMS"),
        64 * 1024,
    )
    .await?;
    release(&meta, std::str::from_utf8(&sums).ok()?)
}

async fn check(index: usize) {
    if let Ok(Some(candidate)) = tokio::time::timeout(Duration::from_secs(8), fetch(index)).await {
        let mut current = CURRENT.write().unwrap();
        if downloads::version_newer(&candidate.version, &current.version) {
            *current = candidate;
        }
    }
}
pub(crate) async fn refresh() {
    let mut checked = LAST.lock().await;
    if checked.is_some_and(|t| t.elapsed() < Duration::from_secs(300)) {
        return;
    }
    tokio::join!(check(0), check(1));
    *checked = Some(Instant::now());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_release_required() {
        let names = MODES.map(|mode| format!("D2RNav-4.5.1-zhCN-{mode}.zip"));
        let meta = serde_json::json!({"tag_name":"v4.5.1","assets":names.iter().map(|n|serde_json::json!({"name":n})).collect::<Vec<_>>()});
        let sums = names
            .iter()
            .map(|n| format!("{}  {n}\n", "a".repeat(64)))
            .collect::<String>();
        assert_eq!(
            release(&meta, &sums).unwrap().payload("MapWalk").version,
            "4.5.1"
        );
        assert!(release(&meta, sums.lines().next().unwrap()).is_none());
        assert!(release(&meta, &sums.repeat(2)).is_none());
        assert!(release(&meta, &sums.replace("aaaa", "xxxx")).is_none());
        assert!(release(
            &serde_json::json!({"tag_name":"v4.5.1-beta.1","assets":meta["assets"]}),
            &sums
        )
        .is_none());
    }
    #[test]
    fn legacy_and_future_navigation_versions() {
        let mut group = super::super::GeneratorFeatureGroup {
            id: "d2rnav_full".into(),
            recipe_version: 1,
            fingerprint: "4.0.0-zhCN-Full".into(),
            reused_from_source: false,
        };
        assert!(outdated(std::slice::from_ref(&group)));
        assert!(
            crate::domain::mod_processing::validate_feature_group_entries(
                std::slice::from_ref(&group),
                7
            )
            .is_ok()
        );
        group.fingerprint = "4.20.0-zhCN-Full".into();
        assert!(!outdated(std::slice::from_ref(&group)));
        group.fingerprint = "4.2.0-zhCN-Map".into();
        assert!(installed(&[group]).is_none());
    }
    #[tokio::test]
    #[ignore = "Requires official release endpoints"]
    async fn official_release() {
        let (a, b) = tokio::join!(fetch(0), fetch(1));
        eprintln!(
            "GitHub {:?}, Gitee {:?}",
            a.as_ref().map(|r| &r.version),
            b.as_ref().map(|r| &r.version)
        );
        use crate::application::task_runtime::{TaskRequest, TaskRuntime};
        let remote = b.or(a).expect("at least one mirror");
        for mode in MODES {
            let p = remote.payload(mode);
            let runtime = TaskRuntime::new(4);
            let task = runtime
                .begin(TaskRequest::new("mod-resource-install"))
                .unwrap();
            let tmp = super::super::TemporaryDirectory::create(
                std::env::temp_dir().join(format!("nav-test-{}", uuid::Uuid::new_v4())),
            )
            .unwrap();
            let path = tmp.path().join("check.zip");
            downloads::test_release_download(&p, &path, &task)
                .await
                .unwrap();
            eprintln!(
                "verified {} {mode}: {} bytes",
                p.version,
                std::fs::metadata(&path).unwrap().len()
            );
            if p.version == latest() {
                assert_eq!(p.sha256, payload(mode).sha256);
            }
        }
    }
}
