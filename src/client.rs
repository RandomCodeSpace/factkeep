//! The part that runs on each machine: settings, calls to the server, and hooks.

use crate::{api::Hook, keys, store::Refused};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{fs, io::Read, path::PathBuf, process::Command, time::Duration};

#[derive(Serialize, Deserialize)]
struct Settings {
    url: String,
    key: String,
}

pub fn home() -> Result<PathBuf> {
    std::env::home_dir().context("this user has no home folder")
}

fn settings_path() -> Result<PathBuf> {
    match std::env::var_os("FACTKEEP_CONFIG") {
        Some(path) => Ok(path.into()),
        None => Ok(home()?.join(".config/factkeep/config.json")),
    }
}

/// Makes a key on this machine and returns its hash. Only the hash goes to the server.
pub fn init(url: &str) -> Result<String> {
    if !url.starts_with("https://") && !url.starts_with("http://127.0.0.1") {
        bail!("the address must start with https://");
    }
    let path = settings_path()?;
    let key = match fs::read(&path) {
        Ok(old) => serde_json::from_slice::<Settings>(&old).context("the settings file is damaged")?.key,
        Err(_) => keys::generate()?,
    };
    fs::create_dir_all(path.parent().context("the settings path has no folder")?)?;
    let text = serde_json::to_vec_pretty(&Settings { url: url.trim_end_matches('/').into(), key: key.clone() })?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&path)?, &text)?;
    Ok(keys::hash(&key))
}

pub struct Client {
    agent: ureq::Agent,
    settings: Settings,
}

impl Client {
    pub fn new(timeout: Duration) -> Result<Self> {
        let path = settings_path()?;
        let text = fs::read(&path).with_context(|| format!("no settings in {}. Run factkeep init", path.display()))?;
        let agent = ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false).build().into();
        Ok(Self { agent, settings: serde_json::from_slice(&text)? })
    }

    pub fn call(&self, op: &str, body: &[u8]) -> Result<String> {
        let mut response = self
            .agent
            .post(format!("{}/v1/{op}", self.settings.url))
            .header("Authorization", format!("Bearer {}", self.settings.key))
            .header("Content-Type", "application/json")
            .send(body)?;
        let text = response.body_mut().read_to_string()?;
        match response.status().as_u16() {
            200 => Ok(text),
            422 => Err(Refused(text).into()),
            401 => bail!("the server does not know the key of this machine"),
            code => bail!("the server answered with status {code}"),
        }
    }
}

/// Changes a Git address to `owner/repo`.
pub fn repo_name(remote: &str) -> Option<String> {
    let path = remote.trim().trim_end_matches('/').trim_end_matches(".git");
    let path = path.split_once("://").map_or(path, |(_, rest)| rest);
    let mut parts = path.rsplit(['/', ':']);
    let (repo, owner) = (parts.next()?, parts.next()?);
    parts.next()?; // Without a host, this is a folder and not a remote.
    let name = format!("{owner}/{repo}").to_lowercase();
    (!repo.is_empty() && !owner.is_empty() && !name.contains(char::is_whitespace)).then_some(name)
}

/// Asks Git, because worktrees keep their settings in a different folder.
pub fn git_project(folder: &str) -> Option<String> {
    let mut git = Command::new("git");
    git.args(["-C", folder, "remote", "get-url", "origin"]);
    #[cfg(windows)] // Do not open a console window for each hook.
    std::os::windows::process::CommandExt::creation_flags(&mut git, 0x0800_0000);
    let out = git.output().ok()?;
    out.status.success().then(|| repo_name(&String::from_utf8_lossy(&out.stdout)))?
}

/// The name for a folder without a Git remote.
pub fn local_project(folder: &str) -> String {
    let last = folder.split(['/', '\\']).rfind(|p| !p.is_empty()).unwrap_or("unknown").to_lowercase();
    let clean = |c: char| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' };
    format!("local/{}", last.chars().take(80).map(clean).collect::<String>())
}

#[derive(Deserialize)]
struct HookInput {
    hook_event_name: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    cwd: String,
    prompt: Option<String>,
}

/// Reads a hook event and prints the context for the agent.
pub fn hook() -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let input: HookInput = serde_json::from_str(&input).context("this is not a hook event")?;
    let prompt = match input.hook_event_name.as_str() {
        "SessionStart" => None,
        _ => Some(input.prompt.unwrap_or_default().chars().take(4000).collect()),
    };
    if prompt.as_ref().is_some_and(String::is_empty) {
        return Ok(());
    }
    let project = git_project(&input.cwd).unwrap_or_else(|| local_project(&input.cwd));
    let request = Hook { project, session: input.session_id, prompt };
    let context = Client::new(Duration::from_secs(1))?.call("hook", &serde_json::to_vec(&request)?)?;
    if !context.is_empty() {
        println!(
            "{}",
            serde_json::json!({"hookSpecificOutput": {"hookEventName": input.hook_event_name, "additionalContext": context}})
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_names() {
        for remote in [
            "https://github.com/Owner/Repo.git",
            "git@github.com:Owner/Repo.git",
            "ssh://git@github.com:22/Owner/Repo",
            "https://user:pass@github.com/Owner/Repo/",
        ] {
            assert_eq!(repo_name(remote).as_deref(), Some("owner/repo"), "{remote}");
        }
        assert_eq!(repo_name("../repo"), None);
        assert_eq!(repo_name(""), None);
        assert_eq!(local_project(r"C:\Users\Me\My Notes\"), "local/my-notes");
        assert_eq!(local_project("/home/me"), "local/me");
    }
}
