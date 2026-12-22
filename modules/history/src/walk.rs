use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cell_sdk::{Method, Response};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;

use crate::{CHAIN, Error, INPUT, Repository, Result, Transport, oid};

#[derive(Deserialize)]
struct Ref {
    #[serde(rename = "ref")]
    name: String,
    object: Object,
}

#[derive(Deserialize)]
struct Object {
    sha: String,
}

#[derive(Deserialize)]
struct Details {
    tree: Object,
    message: String,
    author: Option<CommitAuthor>,
}

#[derive(Debug, Deserialize)]
pub struct CommitAuthor {
    pub name: String,
    pub email: String,
}

#[derive(Deserialize)]
struct Item {
    sha: String,
    parents: Vec<Object>,
    commit: Details,
}

/// An entry checked against the expected SHA and sole-parent chain.
#[derive(Debug)]
pub struct Commit {
    pub sha: String,
    pub tree: String,
    pub message: String,
    pub author: Option<CommitAuthor>,
    pub parent: Option<String>,
}

pub struct Page {
    pub head: String,
    pub commits: Vec<Commit>,
    pub continuation: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    head: Option<String>,
    proof: Option<String>,
    continuation: Option<String>,
}

impl<T: Transport> Repository<T> {
    /// # Errors
    /// Only accept an exact official branch response.
    pub async fn head(&self) -> Result<String> {
        let reference: Ref = self
            .api(
                Method::Get,
                &format!("git/ref/heads/{}", self.branch),
                vec![],
            )
            .await?;
        if reference.name != format!("refs/heads/{}", self.branch) || !oid(&reference.object.sha) {
            return Err(CHAIN);
        }
        Ok(reference.object.sha)
    }

    /// # Errors
    /// The caller must start from a verified ref or an authenticated continuation.
    pub async fn commits(&self, start: &str, limit: usize) -> Result<Vec<Commit>> {
        if !oid(start) || !(1..=100).contains(&limit) {
            return Err(CHAIN);
        }
        let items: Vec<Item> = self
            .api(
                Method::Get,
                &format!("commits?sha={start}&per_page={limit}"),
                vec![],
            )
            .await?;
        if items.is_empty() || items.len() > limit {
            return Err(CHAIN);
        }
        let mut expected = Some(start.to_owned());
        let mut commits = Vec::with_capacity(items.len());
        for Item {
            sha,
            parents,
            commit,
        } in items
        {
            if expected.as_deref() != Some(sha.as_str())
                || !oid(&commit.tree.sha)
                || parents.len() > 1
            {
                return Err(CHAIN);
            }
            expected = parents.into_iter().next().map(|obj| obj.sha);
            if expected.as_ref().is_some_and(|id| !oid(id) || *id == sha) {
                return Err(CHAIN);
            }
            commits.push(Commit {
                sha,
                tree: commit.tree.sha,
                message: commit.message,
                author: commit.author,
                parent: expected.clone(),
            });
        }
        Ok(commits)
    }

    /// # Errors
    /// No ref or malformed commit list.
    pub async fn describe(&self) -> Result<Value> {
        let sha = self.head().await?;
        let head = self.commits(&sha, 1).await?.pop().ok_or(CHAIN)?;
        Ok(json!({"head":sha,"tree":head.tree,"branch":self.branch,"proof":self.sign("git",&sha)}))
    }

    // The service is stateless. Bind positions to an authenticated member and
    // an append-only repository. Credential rotation invalidates old positions.
    fn signer(&self, purpose: &str, payload: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.token.as_bytes())
            .expect("HMAC supports all key sizes");
        for field in [
            "th/history/1",
            &self.name,
            &self.branch,
            &self.workspace,
            &self.member,
            purpose,
            payload,
        ] {
            mac.update(&(field.len() as u64).to_be_bytes());
            mac.update(field.as_bytes());
        }
        mac
    }

    pub(crate) fn sign(&self, purpose: &str, payload: &str) -> String {
        let mac = self.signer(purpose, payload).finalize().into_bytes();
        format!("{payload}.{}", URL_SAFE_NO_PAD.encode(mac))
    }

    pub(crate) fn verify<'a>(&self, purpose: &str, value: &'a str) -> Result<&'a str> {
        if value.len() > 128 {
            return Err(INPUT);
        }
        let (payload, tag) = value.rsplit_once('.').ok_or(INPUT)?;
        let bytes = URL_SAFE_NO_PAD.decode(tag).map_err(|_| INPUT)?;
        self.signer(purpose, payload)
            .verify_slice(&bytes)
            .map_err(|_| INPUT)?;
        Ok(payload)
    }

    /// # Errors
    /// A cursor cannot be moved to a different request, repository or member.
    pub async fn page(&self, purpose: &str, cursor: Option<&str>, limit: usize) -> Result<Page> {
        let (head, start) = if let Some(cursor) = cursor {
            let value = self.verify(purpose, cursor).map_err(|_| {
                Error::new(
                    400,
                    "invalid_continuation",
                    "Resume the original read from the current official head.",
                )
            })?;
            let (head, start) = value.split_once(':').ok_or(INPUT)?;
            (head.to_owned(), start.to_owned())
        } else {
            let head = self.head().await?;
            (head.clone(), head)
        };
        let commits = self.commits(&start, limit).await?;
        let continuation = commits
            .last()
            .and_then(|c| c.parent.as_ref())
            .map(|id| self.sign(purpose, &format!("{head}:{id}")));
        Ok(Page {
            head,
            commits,
            continuation,
        })
    }
}

/// # Errors
/// Reject unrecognized input, a changed starting head or an unverifiable chain.
pub async fn checkpoints<T: Transport>(repo: &Repository<T>, body: &[u8]) -> Result<Response> {
    let query: Query = serde_json::from_slice(body).map_err(|_| INPUT)?;
    let cursor = if let Some(proof) = query.proof {
        let pinned = repo.verify("git", &proof)?;
        if !oid(pinned) || query.head.as_deref() != Some(pinned) || query.continuation.is_some() {
            return Err(INPUT);
        }
        Some(repo.sign("checkpoints", &format!("{pinned}:{pinned}")))
    } else {
        query.continuation
    };
    let page = repo.page("checkpoints", cursor.as_deref(), 64).await?;
    if query.head.is_some_and(|head| head != page.head) {
        return Err(Error::new(
            409,
            "head_changed",
            "Inspect the latest head before resuming.",
        ));
    }
    let commits: Vec<_> = page
        .commits
        .iter()
        .map(|c| {
            json!({
                "sha":c.sha,"tree":c.tree,"parent":c.parent,"proof":repo.sign("git",&c.sha)
            })
        })
        .collect();
    Ok(Response::json(
        200,
        &json!({"head":page.head,"commits":commits,"continuation":page.continuation}),
    ))
}
