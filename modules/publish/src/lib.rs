//! One reviewed tree, one single-parent commit and one recoverable receipt.
//! Official history is authoritative even after an interrupted ref update.
mod resources;
mod tree;

use cell_sdk::{Method, Response};
use history::{
    CHAIN, Commit, CommitAuthor, INPUT, LIMIT, Repository, Result, Transport, UPSTREAM, oid,
};
use serde::Deserialize;
use serde_json::{Value, json};
use th_resources::{
    GitAuthor, team_account_trailers, valid_author_message, valid_legacy_message, valid_message,
    valid_team_account_name,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    request_id: String,
    base: String,
    expected_tree: String,
    message: String,
    author: Option<GitAuthor>,
    team_account_name: Option<String>,
    continuation: Option<String>,
    files: Option<Vec<tree::Change>>,
    scope: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Object {
    sha: String,
}

#[derive(Deserialize)]
struct Candidate {
    sha: String,
    tree: Object,
    message: String,
    author: Option<CommitAuthor>,
    parents: Vec<Object>,
}

enum Evidence {
    Current(String),
    Confirmed(String),
    Other(Response),
}

impl Publication {
    fn validate(&self, read_only: bool) -> Result<()> {
        let check_message = match (read_only, &self.team_account_name, &self.author) {
            (true, None, None) => valid_legacy_message,
            (true, None, Some(_)) => valid_author_message,
            _ => valid_message,
        };
        if self.request_id.is_empty()
            || self.request_id.len() > 128
            || !self
                .request_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            || !oid(&self.base)
            || !oid(&self.expected_tree)
            || !check_message(&self.message)
            || self.author.as_ref().is_some_and(|author| !author.valid())
            || self
                .team_account_name
                .as_ref()
                .is_some_and(|name| self.author.is_none() || !valid_team_account_name(name))
        {
            return Err(INPUT);
        }
        Ok(())
    }

    fn text(&self, member: &str) -> String {
        let account = match (&self.team_account_name, &self.author) {
            (Some(name), _) => team_account_trailers(name, member),
            (None, Some(_)) => format!("Team-Account: {member}"),
            (None, None) => format!("Team-Harness-Actor: {member}"),
        };
        format!(
            "{}\n\nTeam-Harness-Request: {}\n{account}",
            self.message, self.request_id
        )
    }

    fn author_matches(&self, actual: Option<&CommitAuthor>) -> bool {
        self.author.as_ref().is_none_or(|author| {
            actual.is_some_and(|actual| actual.name == author.name && actual.email == author.email)
        })
    }

    fn receipt(&self, status: u16, commit: &str) -> Response {
        Response::json(
            status,
            &json!({"request_id":self.request_id,"commit":commit,"tree":self.expected_tree}),
        )
    }

    fn pending(&self, head: Option<&str>, reason: &str, next: Option<&str>) -> Response {
        Response::json(
            202,
            &json!({
                "request_id":self.request_id,"head":head,"reason":reason,"continuation":next,
                "lookup":"v1/publishes/lookup"
            }),
        )
    }

    fn compare(&self, member: &str, head: &str, candidate: &Commit) -> Evidence {
        if candidate.message == self.text(member)
            && candidate.tree == self.expected_tree
            && self.author_matches(candidate.author.as_ref())
        {
            Evidence::Confirmed(candidate.sha.clone())
        } else {
            Evidence::Other(Response::json(
                409,
                &json!({
                    "name":"team_version_changed","message":"A different change occupies the reviewed base.",
                    "data":{"request_id":self.request_id,"head":head}
                }),
            ))
        }
    }

    async fn inspect<T: Transport>(&self, repo: &Repository<T>) -> Result<Evidence> {
        let mut purpose = if let Some(author) = &self.author {
            format!(
                "receipt-author:{}",
                json!([
                    self.request_id,
                    self.base,
                    self.expected_tree,
                    self.message,
                    author
                ])
            )
        } else {
            // Preserve existing lookup continuations for requests from older clients.
            format!(
                "receipt:{}:{}:{}:{}",
                self.request_id, self.base, self.expected_tree, self.message
            )
        };
        if let Some(name) = &self.team_account_name {
            purpose.push(':');
            purpose.push_str(&json!(name).to_string());
        }
        let page = match repo.page(&purpose, self.continuation.as_deref(), 16).await {
            Ok(page) => page,
            Err(CHAIN) => {
                return Ok(Evidence::Other(self.pending(
                    None,
                    "incomplete_history",
                    None,
                )));
            }
            Err(error) => return Err(error),
        };
        let first = page.commits.first().ok_or(CHAIN)?;
        if page.head == self.base && first.sha == self.base {
            return Ok(Evidence::Current(first.tree.clone()));
        }
        for entry in &page.commits {
            if entry.parent.as_deref() == Some(self.base.as_str()) {
                return Ok(self.compare(repo.member(), &page.head, entry));
            }
        }
        let reason = if page.continuation.is_some() {
            "more_history"
        } else {
            "incomplete_history"
        };
        Ok(Evidence::Other(self.pending(
            Some(&page.head),
            reason,
            page.continuation.as_deref(),
        )))
    }

    async fn lookup<T: Transport>(&self, repo: &Repository<T>) -> Result<Response> {
        Ok(match self.inspect(repo).await? {
            Evidence::Current(_) => self.pending(Some(&self.base), "base_current", None),
            Evidence::Confirmed(commit) => self.receipt(200, &commit),
            Evidence::Other(reply) => reply,
        })
    }

    async fn advance<T: Transport>(&self, repo: &Repository<T>) -> Result<Response> {
        let message = self.text(repo.member());
        let author = self.author.as_ref().map_or_else(
            || json!({"name":repo.member(),"email":format!("{}@members.invalid",repo.member())}),
            |author| json!(author),
        );
        let body = json!({
            "message":message,"parents":[self.base],"tree":self.expected_tree,
            "author":author,
            "committer":{"name":"Team Harness","email":"service@team-harness.invalid"}
        });
        let candidate: Candidate = repo
            .api(Method::Post, "git/commits", body.to_string().into_bytes())
            .await?;
        if !oid(&candidate.sha)
            || candidate.tree.sha != self.expected_tree
            || candidate.message != message
            || !self.author_matches(candidate.author.as_ref())
            || candidate.parents.len() != 1
            || candidate.parents[0].sha != self.base
        {
            return Err(UPSTREAM);
        }
        let path = format!("git/refs/heads/{}", repo.branch());
        let change = json!({"sha":candidate.sha,"force":false});
        // Losing the PATCH reply and losing the race both require a read, not a second write.
        let _: Result<Value> = repo
            .api(Method::Patch, &path, change.to_string().into_bytes())
            .await;
        match repo.head().await {
            Ok(head) if head == candidate.sha => Ok(self.receipt(201, &head)),
            Ok(head) if head == self.base => Ok(self.pending(Some(&head), "base_current", None)),
            Ok(_) => Ok(self
                .lookup(repo)
                .await
                .unwrap_or_else(|_| self.pending(None, "incomplete_history", None))),
            Err(_) => Ok(self.pending(None, "incomplete_history", None)),
        }
    }

    async fn publish<T: Transport>(&mut self, repo: &Repository<T>) -> Result<Response> {
        if self.continuation.is_some() {
            return Err(INPUT);
        }
        let files = self.files.take().ok_or(INPUT)?;
        let scope = self.scope.take().ok_or(INPUT)?;
        tree::scope(&scope, &files)?;
        let (base, prior) = match self.inspect(repo).await? {
            Evidence::Other(response) => return Ok(response),
            Evidence::Current(base) => (base, None),
            Evidence::Confirmed(id) => {
                let basis = repo.commits(&self.base, 1).await?.pop().ok_or(CHAIN)?;
                (basis.tree, Some(id))
            }
        };
        // Rebuild even on replay. A request ID alone proves nothing about the supplied bytes.
        tree::prepare(repo, &base, &self.expected_tree, files).await?;
        if let Some(id) = prior {
            return Ok(self.receipt(200, &id));
        }
        self.advance(repo).await
    }
}

/// Run only after verifying active membership and, for a write, editor access.
/// # Errors
/// Invalid requests, authorization scope, invalid resources and upstream failures
/// are reported separately from a publication with an uncertain outcome.
pub async fn handle<T: Transport>(
    repo: &Repository<T>,
    body: Vec<u8>,
    read_only: bool,
) -> Result<Response> {
    if body.len() > 4 * 1024 * 1024 {
        return Err(LIMIT);
    }
    let mut publication: Publication = serde_json::from_slice(&body).map_err(|_| INPUT)?;
    drop(body);
    publication.validate(read_only)?;
    if read_only {
        if publication.files.is_some() || publication.scope.is_some() {
            return Err(INPUT);
        }
        publication.lookup(repo).await
    } else {
        publication.publish(repo).await
    }
}
