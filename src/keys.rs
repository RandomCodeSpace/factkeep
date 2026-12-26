//! Access keys. The server stores only hashes, in a file that is not part of the backup.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{fs, io::ErrorKind, path::PathBuf};

/// The owner of the key that made a request.
#[derive(Clone, Debug, PartialEq)]
pub struct Caller {
    pub name: String,
    /// The only project that this key can open. `None` opens all projects.
    pub project: Option<String>,
}

pub fn hash(key: &str) -> String {
    hex(&Sha256::digest(key.as_bytes()))
}

pub fn generate() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no random data: {e}"))?;
    Ok(format!("fk_{}", hex(&bytes)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// One line for each key: name, hash, and a project or `*`.
pub struct Keys(pub PathBuf);

impl Keys {
    fn read(&self) -> Result<Vec<(String, Caller)>> {
        let text = match fs::read_to_string(&self.0) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
            other => other.with_context(|| format!("cannot read {}", self.0.display()))?,
        };
        Ok(text
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let (name, hash, project) = (parts.next()?, parts.next()?, parts.next()?);
                let project = (project != "*").then(|| project.to_owned());
                Some((hash.to_owned(), Caller { name: name.to_owned(), project }))
            })
            .collect())
    }

    fn write(&self, keys: &[(String, Caller)]) -> Result<()> {
        let text: String =
            keys.iter().map(|(hash, c)| format!("{} {hash} {}\n", c.name, c.project.as_deref().unwrap_or("*"))).collect();
        let new = self.0.with_extension("new");
        fs::write(&new, text)?;
        fs::rename(new, &self.0).with_context(|| format!("cannot write {}", self.0.display()))
    }

    /// Reads the file for each request, so that a revoked key stops immediately.
    pub fn check(&self, key: &str) -> Result<Option<Caller>> {
        let hash = hash(key);
        Ok(self.read()?.into_iter().find(|(h, _)| *h == hash).map(|(_, caller)| caller))
    }

    pub fn add(&self, name: &str, hash: &str, project: Option<String>) -> Result<()> {
        let mut keys = self.read()?;
        if name.is_empty() || name.contains(char::is_whitespace) {
            bail!("a key name must not contain spaces");
        }
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("this is not a key hash. Run `factkeep init` on the client to get it");
        }
        if keys.iter().any(|(_, c)| c.name == name) {
            bail!("the key {name} exists. Revoke it first");
        }
        keys.push((hash.to_lowercase(), Caller { name: name.into(), project }));
        self.write(&keys)
    }

    pub fn revoke(&self, name: &str) -> Result<()> {
        let mut keys = self.read()?;
        let before = keys.len();
        keys.retain(|(_, c)| c.name != name);
        if keys.len() == before {
            bail!("there is no key {name}");
        }
        self.write(&keys)
    }

    pub fn list(&self) -> Result<Vec<Caller>> {
        Ok(self.read()?.into_iter().map(|(_, caller)| caller).collect())
    }
}
