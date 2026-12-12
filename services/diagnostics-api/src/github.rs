//! A minimal GitHub issues client for the triage endpoint, behind a trait so tests can use
//! [`FakeIssues`] and never touch the network.

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

const API: &str = "https://api.github.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[async_trait]
pub trait IssueTracker: Send + Sync {
    /// Opens an issue; returns its `html_url`.
    async fn create_issue(&self, title: &str, body: &str, labels: &[&str]) -> anyhow::Result<String>;
    /// Comments on the issue at `issue_url` (which must belong to the tracker's repository).
    async fn comment(&self, issue_url: &str, body: &str) -> anyhow::Result<()>;
}

/// The issue number of `https://github.com/{repo}/issues/{n}` (repository compared
/// case-insensitively; a trailing slash, query or fragment is ignored). `None` for any other
/// host, repository or path shape, so a stored URL can never aim a comment elsewhere.
pub fn issue_number(issue_url: &str, repo: &str) -> Option<u64> {
    let rest = issue_url.strip_prefix("https://github.com/")?;
    let rest = rest.split(['#', '?']).next()?.trim_end_matches('/');
    let parts: Vec<&str> = rest.split('/').collect();
    let [owner, name, "issues", n] = parts[..] else { return None };
    let (ro, rn) = repo.split_once('/')?;
    if !owner.eq_ignore_ascii_case(ro) || !name.eq_ignore_ascii_case(rn) {
        return None;
    }
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse::<u64>().ok().filter(|n| *n > 0)
}

pub struct GitHubIssues {
    client: reqwest::Client,
    token: String,
    repo: String,
}

impl GitHubIssues {
    pub fn new(token: impl Into<String>, repo: impl Into<String>) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent("cliplite-diagnostics")
            .build()
            .context("build GitHub client")?;
        Ok(GitHubIssues { client, token: token.into(), repo: repo.into() })
    }

    async fn post(&self, url: &str, body: serde_json::Value) -> anyhow::Result<bytes::Bytes> {
        let resp = self
            .client
            .post(url)
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("Content-Type", "application/json")
            .body(serde_json::to_vec(&body)?)
            .send()
            .await
            .context("GitHub request failed")?;
        let status = resp.status();
        let bytes = resp.bytes().await.context("read GitHub response")?;
        if !status.is_success() {
            bail!("GitHub answered {status}");
        }
        Ok(bytes)
    }
}

#[async_trait]
impl IssueTracker for GitHubIssues {
    async fn create_issue(&self, title: &str, body: &str, labels: &[&str]) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        struct Created {
            html_url: String,
        }
        let url = format!("{API}/repos/{}/issues", self.repo);
        let bytes = self.post(&url, json!({ "title": title, "body": body, "labels": labels })).await?;
        let created: Created = serde_json::from_slice(&bytes).context("parse GitHub issue response")?;
        Ok(created.html_url)
    }

    async fn comment(&self, issue_url: &str, body: &str) -> anyhow::Result<()> {
        let Some(n) = issue_number(issue_url, &self.repo) else {
            bail!("issue url does not belong to {}", self.repo);
        };
        let url = format!("{API}/repos/{}/issues/{n}/comments", self.repo);
        self.post(&url, json!({ "body": body })).await?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedIssue {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
}

/// Records calls instead of making them; issue numbers count up from 1.
pub struct FakeIssues {
    repo: String,
    pub created: Mutex<Vec<CreatedIssue>>,
    /// (issue url, comment body)
    pub comments: Mutex<Vec<(String, String)>>,
}

impl FakeIssues {
    pub fn new(repo: &str) -> Self {
        FakeIssues { repo: repo.to_string(), created: Mutex::default(), comments: Mutex::default() }
    }
}

#[async_trait]
impl IssueTracker for FakeIssues {
    async fn create_issue(&self, title: &str, body: &str, labels: &[&str]) -> anyhow::Result<String> {
        let mut created = self.created.lock().unwrap();
        created.push(CreatedIssue {
            title: title.to_string(),
            body: body.to_string(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
        });
        Ok(format!("https://github.com/{}/issues/{}", self.repo, created.len()))
    }

    async fn comment(&self, issue_url: &str, body: &str) -> anyhow::Result<()> {
        if issue_number(issue_url, &self.repo).is_none() {
            bail!("issue url does not belong to {}", self.repo);
        }
        self.comments.lock().unwrap().push((issue_url.to_string(), body.to_string()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_number_parses_urls_in_the_repo() {
        let r = "ElvisOkereke/ClipLite";
        for (url, n) in [
            ("https://github.com/ElvisOkereke/ClipLite/issues/12", Some(12)),
            ("https://github.com/elvisokereke/cliplite/issues/12/", Some(12)),
            ("https://github.com/ElvisOkereke/ClipLite/issues/12#issuecomment-5", Some(12)),
            ("https://github.com/ElvisOkereke/ClipLite/issues/12?x=1", Some(12)),
            ("https://github.com/ElvisOkereke/ClipLite/issues/0", None),
            ("https://github.com/ElvisOkereke/ClipLite/issues/abc", None),
            ("https://github.com/ElvisOkereke/ClipLite/issues/", None),
            ("https://github.com/ElvisOkereke/ClipLite/pull/12", None),
            ("https://github.com/ElvisOkereke/ClipLite/issues/12/extra", None),
            ("https://github.com/ElvisOkereke/Other/issues/12", None),
            ("https://github.com/Other/ClipLite/issues/12", None),
            ("https://github.com.evil.example/ElvisOkereke/ClipLite/issues/12", None),
            ("http://github.com/ElvisOkereke/ClipLite/issues/12", None),
            ("https://evil.example/ElvisOkereke/ClipLite/issues/12", None),
            ("https://user@github.com/ElvisOkereke/ClipLite/issues/12", None),
            ("https://github.com/ElvisOkereke/ClipLite/issues/99999999999999999999", None),
            ("", None),
        ] {
            assert_eq!(issue_number(url, r), n, "{url}");
        }
    }

    #[tokio::test]
    async fn fake_tracker_records_and_checks_the_repo() {
        let f = FakeIssues::new("o/r");
        let url = f.create_issue("t", "b", &["bug"]).await.unwrap();
        assert_eq!(url, "https://github.com/o/r/issues/1");
        f.comment(&url, "hi").await.unwrap();
        assert!(f.comment("https://github.com/x/y/issues/1", "hi").await.is_err());
        assert_eq!(f.comments.lock().unwrap().len(), 1);
    }
}
