use crate::resources::{SCOPE, STRUCTURE};
use base64::{Engine, engine::general_purpose::STANDARD};
use cell_sdk::Method;
use history::{Error, INPUT, LIMIT, Repository, Result, Transport, UPSTREAM, oid};
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
use th_resources as resources;

pub const MISMATCH: Error = Error::new(
    422,
    "tree_mismatch",
    "The published files must match the reviewed root tree.",
);
const MAX: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
pub struct Change {
    path: String,
    mode: Option<String>,
    #[serde(flatten)]
    content: Content,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, untagged)]
enum Content {
    Text { content: String },
    Binary { base64: String },
    Link { sha: Value },
}

impl Change {
    fn mode(&self) -> Result<&str> {
        match (self.mode.as_deref(), &self.content) {
            (Some(mode), _) if resources::valid_mode(mode) => Ok(mode),
            (None, Content::Link { sha: Value::Null }) => Ok("100644"),
            _ => Err(STRUCTURE),
        }
    }
}

pub fn scope(paths: &[String], files: &[Change]) -> Result<()> {
    if paths.is_empty() || paths.len() != files.len() {
        return Err(SCOPE);
    }
    let mut selected: BTreeSet<_> = paths.iter().collect();
    for change in files {
        if !resources::allowed(&change.path) || !selected.remove(&change.path) {
            return Err(SCOPE);
        }
        change.mode()?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Listing {
    sha: String,
    truncated: bool,
    tree: Vec<Node>,
}
#[derive(Deserialize)]
struct Node {
    path: String,
    mode: String,
    sha: String,
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct Created {
    sha: String,
}

type Index = BTreeMap<String, (String, String)>;

fn index(nodes: Vec<Node>) -> Result<Index> {
    let mut index = BTreeMap::new();
    for node in nodes {
        if node.kind == "tree" && node.mode == "040000" {
            continue;
        }
        if node.kind != "blob"
            || !oid(&node.sha)
            || !resources::valid_mode(&node.mode)
            || index.insert(node.path, (node.mode, node.sha)).is_some()
        {
            return Err(STRUCTURE);
        }
    }
    Ok(index)
}

fn blob(path: &str, bytes: &[u8]) -> Result<String> {
    if resources::metadata(path).is_some_and(|meta| !meta.valid(bytes)) {
        return Err(STRUCTURE);
    }
    let mut digest = Sha1::new();
    digest.update(format!("blob {}\0", bytes.len()));
    digest.update(bytes);
    Ok(format!("{:x}", digest.finalize()))
}

fn apply(index: &mut Index, file: &Change) -> Result<()> {
    let path = &file.path;
    let mode = file.mode()?.to_owned();
    let sha = match &file.content {
        Content::Text { content } => blob(path, content.as_bytes())?,
        Content::Binary { base64 } => blob(path, &STANDARD.decode(base64).map_err(|_| INPUT)?)?,
        Content::Link {
            sha: Value::String(id),
        } => {
            let Some((old, known)) = index.get(path) else {
                return Err(SCOPE);
            };
            if known != id || old == &mode {
                return Err(SCOPE);
            }
            id.clone()
        }
        Content::Link { sha: Value::Null } => {
            index.remove(path).ok_or(MISMATCH)?;
            return Ok(());
        }
        Content::Link { .. } => return Err(INPUT),
    };
    index.insert(path.clone(), (mode, sha));
    Ok(())
}

fn encode(data: &Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(data).map_err(|_| INPUT)?;
    if bytes.len() > MAX {
        return Err(LIMIT);
    }
    Ok(bytes)
}

async fn entries<T: Transport>(
    repo: &Repository<T>,
    files: Vec<Change>,
    index: &Index,
) -> Result<Vec<Value>> {
    let mut stored = BTreeSet::new();
    let mut entries = Vec::with_capacity(files.len());
    for file in files {
        let mut entry = json!({"path":file.path,"mode":file.mode()?,"type":"blob"});
        match file.content {
            Content::Text { content } => entry["content"] = Value::String(content),
            Content::Link { sha } => entry["sha"] = sha,
            Content::Binary { base64 } => {
                let id = &index.get(&file.path).ok_or(MISMATCH)?.1;
                if stored.insert(id) {
                    let bytes = encode(&json!({"content":base64,"encoding":"base64"}))?;
                    let obj: Created = repo.api(Method::Post, "git/blobs", bytes).await?;
                    if &obj.sha != id {
                        return Err(MISMATCH);
                    }
                }
                entry["sha"] = Value::String(id.clone());
            }
        }
        entries.push(entry);
    }
    Ok(entries)
}

#[derive(Deserialize)]
struct Blob {
    encoding: String,
    content: String,
}

// New bytes were checked in apply(). Fetch only retained metadata, including
// mode-only edits. The authoritative tree supplies every object identifier.
async fn check_retained<T: Transport>(
    repo: &Repository<T>,
    index: &Index,
    files: &[Change],
) -> Result<()> {
    let supplied: BTreeSet<_> = files
        .iter()
        .filter(|file| !matches!(file.content, Content::Link { .. }))
        .map(|file| &file.path)
        .collect();
    let mut retained = BTreeMap::new();
    for (path, (_, sha)) in index {
        if resources::metadata(path).is_none() || supplied.contains(path) {
            continue;
        }
        retained.entry(sha).or_insert_with(Vec::new).push(path);
    }
    // Share the regular upstream request timeout across all metadata reads.
    let deadline = Instant::now() + Duration::from_secs(8);
    for (sha, paths) in retained {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        let mut data: Blob = repo
            .api_with_timeout(
                Method::Get,
                &format!("git/blobs/{sha}"),
                vec![],
                u64::try_from(remaining).map_err(|_| UPSTREAM)?,
            )
            .await?;
        if data.encoding != "base64" {
            return Err(UPSTREAM);
        }
        data.content.retain(|ch| !matches!(ch, '\r' | '\n'));
        let bytes = STANDARD.decode(data.content).map_err(|_| UPSTREAM)?;
        for path in paths {
            if blob(path, &bytes)? != *sha {
                return Err(UPSTREAM);
            }
        }
    }
    Ok(())
}

pub async fn prepare<T: Transport>(
    repo: &Repository<T>,
    base: &str,
    expected: &str,
    files: Vec<Change>,
) -> Result<()> {
    if base == expected {
        return Err(MISMATCH);
    }
    let tree: Listing = repo
        .api(
            Method::Get,
            &format!("git/trees/{base}?recursive=1"),
            vec![],
        )
        .await?;
    if tree.sha != base || tree.truncated {
        return Err(UPSTREAM);
    }
    let mut index = index(tree.tree)?;
    for file in &files {
        apply(&mut index, file)?;
    }
    resources::layout(
        index
            .iter()
            .map(|(path, (mode, _))| (path.as_str(), mode.as_str())),
    )
    .map_err(|err| match err {
        resources::Violation::Scope(_) => SCOPE,
        resources::Violation::Structure(_) => STRUCTURE,
    })?;
    check_retained(repo, &index, &files).await?;
    let entries = entries(repo, files, &index).await?;
    let mut value = json!({"base_tree":base});
    value["tree"] = Value::Array(entries);
    let created: Created = repo.api(Method::Post, "git/trees", encode(&value)?).await?;
    if created.sha != expected {
        return Err(MISMATCH);
    }
    Ok(())
}
