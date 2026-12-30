//! An explicit user action reads the latest stable release. No Xiaomi
//! credentials, cookies, identifiers or system inventory are sent to GitHub.
use super::Backend;
use anyhow::{Context, Result, ensure};
use reqwest::{Client, StatusCode, redirect::Policy};
use semver::Version;
use serde_json::Value;
use std::time::Duration;

const REPO: &str = "https://api.github.com/repos/ALittlePandaMan/HyperConnect";
const LIMIT: usize = 512 * 1024;

#[derive(Debug, Eq, PartialEq)]
pub enum Update {
    Unpublished,
    Current,
    New(Version),
}

impl Backend {
    pub fn check_for_update(
        &self,
        current: &'static str,
    ) -> tokio::task::JoinHandle<Result<Update>> {
        self.runtime.spawn(latest(current))
    }
}

async fn latest(current: &str) -> Result<Update> {
    let client = Client::builder()
        .user_agent("HyperConnect-update-check")
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    let mut response = client.get(format!("{REPO}/releases/latest")).send().await?;
    if response.status() == StatusCode::NOT_FOUND {
        // Distinguish an empty release history from an inaccessible repository.
        ensure!(client.get(REPO).send().await?.status() == StatusCode::OK);
        return Ok(Update::Unpublished);
    }
    ensure!(response.status() == StatusCode::OK);
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= LIMIT - body.len());
        body.extend_from_slice(&chunk);
    }
    compare(current, &serde_json::from_slice(&body)?)
}

fn compare(current: &str, release: &Value) -> Result<Update> {
    ensure!(release["draft"] == false && release["prerelease"] == false);
    let tag = release["tag_name"]
        .as_str()
        .and_then(|tag| tag.strip_prefix('v'))
        .context("expected a v-prefixed release")?;
    let version = Version::parse(tag)?;
    ensure!(version.pre.is_empty() && version.build.is_empty());
    Ok(
        if version.cmp_precedence(&Version::parse(current)?).is_gt() {
            Update::New(version)
        } else {
            Update::Current
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compare_stable_versions_numerically() {
        let r = json!({"draft":false,"prerelease":false,"tag_name":"v0.10.0"});
        assert_eq!(
            compare("0.9.8", &r).unwrap(),
            Update::New(Version::new(0, 10, 0))
        );
        for current in ["0.10.0", "1.0.0"] {
            assert_eq!(compare(current, &r).unwrap(), Update::Current);
        }
    }

    #[test]
    fn reject_unofficial_version_formats_and_hidden_releases() {
        let mut r = json!({"draft":false,"prerelease":false,"tag_name":null});
        for invalid in [
            "v1",
            "v1.0.0-beta",
            "v1.0.0+dev",
            "v1.0.0/other",
            "https://example.org",
        ] {
            r["tag_name"] = json!(invalid);
            assert!(compare("0.1.0", &r).is_err());
        }
        r["tag_name"] = json!("v1.0.0");
        for key in ["draft", "prerelease"] {
            let mut hidden = r.clone();
            hidden[key] = json!(true);
            assert!(compare("0.1.0", &hidden).is_err());
        }
    }
}
