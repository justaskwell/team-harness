//! A protocol-v2, single-want, read-only proxy. Generate discovery and ls-refs
//! locally. Rebuild the fetch request solely from authorized packet lines.
use crate::{Error, INPUT, Repository, Result, Transport, oid};
use cell_sdk::{Request, Response};
use std::{collections::BTreeSet, fmt::Write};

const AD: &str = "application/x-git-upload-pack-advertisement";
const PACK: &str = "application/x-git-upload-pack-result";
const FORBIDDEN: Error = Error::new(
    403,
    "unverified_object",
    "Only verified official commits are available.",
);

fn line(out: &mut String, value: &str) {
    writeln!(out, "{:04x}{value}", value.len() + 5).expect("writing a string");
}

fn response(lines: &[&str], media: &str) -> Response {
    let mut out = String::new();
    for value in lines {
        line(&mut out, value);
    }
    out.push_str("0000");
    Response::bytes(200, media, out.into_bytes())
}

/// # Errors
/// Require the upload-pack service and Git protocol v2.
pub fn advertise(r: &Request) -> Result<Response> {
    if r.query() != Some("service=git-upload-pack") || r.header("git-protocol") != Some("version=2")
    {
        return Err(INPUT);
    }
    Ok(response(
        &[
            "version 2",
            "ls-refs",
            "fetch=wait-for-done",
            "object-format=sha1",
        ],
        AD,
    ))
}

fn packets(mut body: &[u8]) -> Result<(Vec<&str>, Vec<&str>)> {
    let mut caps = vec![];
    let mut args = vec![];
    let mut separated = false;
    while let Some(header) = body.get(..4) {
        if !header.iter().all(u8::is_ascii_hexdigit) {
            return Err(INPUT);
        }
        let len = usize::from_str_radix(std::str::from_utf8(header).map_err(|_| INPUT)?, 16)
            .map_err(|_| INPUT)?;
        match len {
            0 if body.len() == 4 && separated => return Ok((caps, args)),
            1 if !separated => {
                separated = true;
                body = &body[4..];
            }
            5..=65520 if len <= body.len() && caps.len() + args.len() < 4096 => {
                let value = std::str::from_utf8(&body[4..len]).map_err(|_| INPUT)?;
                let value = value.strip_suffix('\n').unwrap_or(value);
                if value.is_empty() || value.chars().any(char::is_control) {
                    return Err(INPUT);
                }
                if separated {
                    args.push(value);
                } else {
                    caps.push(value);
                }
                body = &body[len..];
            }
            _ => return Err(INPUT),
        }
    }
    Err(INPUT)
}

struct Fetch<'a> {
    want: &'a str,
    have: Vec<&'a str>,
    options: Vec<&'a str>,
    done: bool,
}

fn fetch<'a>(args: &[&'a str]) -> Result<Fetch<'a>> {
    let (mut want, mut have, mut options, mut done) = (None, vec![], vec![], false);
    for &arg in args {
        if let Some(id) = arg.strip_prefix("want ") {
            if !oid(id) || want.replace(id).is_some() {
                return Err(FORBIDDEN);
            }
        } else if let Some(id) = arg.strip_prefix("have ") {
            if !oid(id) {
                return Err(FORBIDDEN);
            }
            have.push(id);
        } else if arg == "done" {
            done = true;
        } else if matches!(
            arg,
            "thin-pack" | "ofs-delta" | "no-progress" | "wait-for-done"
        ) {
            options.push(arg);
        } else {
            return Err(FORBIDDEN);
        }
    }
    Ok(Fetch {
        want: want.ok_or(INPUT)?,
        have,
        options,
        done,
    })
}

async fn authorize<T: Transport>(
    repo: &Repository<T>,
    query: &Fetch<'_>,
    proofs: Option<&str>,
) -> Result<String> {
    let mut known = BTreeSet::new();
    if let Some(proofs) = proofs {
        for proof in proofs.split(',') {
            let id = repo.verify("git", proof.trim())?;
            if !oid(id) || known.len() >= 64 {
                return Err(INPUT);
            }
            known.insert(id.to_owned());
        }
    }
    if !known.contains(query.want) {
        let head = repo.head().await?;
        known.insert(head.clone());
        if head != query.want {
            known.extend(
                repo.commits(&head, 64)
                    .await?
                    .into_iter()
                    .map(|item| item.sha),
            );
        }
    }
    if !known.contains(query.want) {
        return Err(FORBIDDEN);
    }
    if !query.have.is_empty() && !query.have.iter().any(|id| known.contains(*id)) {
        known.extend(
            repo.commits(query.want, 64)
                .await?
                .into_iter()
                .map(|item| item.sha),
        );
    }
    let mut out = String::new();
    line(&mut out, "command=fetch");
    out.push_str("0001");
    for opt in &query.options {
        line(&mut out, opt);
    }
    line(&mut out, &format!("want {}", query.want));
    // The branch is linear. A single verified common ancestor is sufficient.
    // Never forward additional speculative haves, local IDs or user capabilities.
    if !query.have.is_empty() {
        let id = query
            .have
            .iter()
            .find(|id| known.contains(**id))
            .ok_or(FORBIDDEN)?;
        line(&mut out, &format!("have {id}"));
    }
    if query.done {
        line(&mut out, "done");
    }
    out.push_str("0000");
    Ok(out)
}

/// # Errors
/// Reject any request other than bounded ref discovery and verified Git reads.
pub async fn upload<T: Transport>(repo: &Repository<T>, r: &Request) -> Result<Response> {
    if r.query().is_some()
        || r.header("git-protocol") != Some("version=2")
        || r.header("content-type") != Some("application/x-git-upload-pack-request")
        || r.header("content-encoding").is_some()
    {
        return Err(INPUT);
    }
    let (caps, args) = packets(r.body())?;
    if caps
        .iter()
        .skip(1)
        .any(|key| *key != "object-format=sha1" && !key.starts_with("agent="))
    {
        return Err(INPUT);
    }
    match caps.first().copied() {
        Some("command=ls-refs") => {
            if !args.iter().all(|arg| {
                matches!(*arg, "peel" | "symrefs" | "unborn") || arg.starts_with("ref-prefix ")
            }) {
                return Err(INPUT);
            }
            let head = repo.head().await?;
            let branch = repo.branch();
            Ok(response(
                &[
                    &format!("{head} HEAD symref-target:refs/heads/{branch}"),
                    &format!("{head} refs/heads/{branch}"),
                ],
                PACK,
            ))
        }
        Some("command=fetch") => {
            let query = fetch(&args)?;
            let body = authorize(repo, &query, r.header("x-th-history")).await?;
            repo.transport
                .pack(repo.pack_request().body(body.into_bytes()))
                .await
        }
        _ => Err(INPUT),
    }
}
