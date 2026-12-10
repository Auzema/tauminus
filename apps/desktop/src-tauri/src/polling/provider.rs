// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{collections::HashSet, time::Duration};

use serde::Deserialize;
use serde_json::{Value, json};
use tauminus_app::ports::{ExecRequest, HostExec};
use tauminus_domain::{HostRef, forge::GithubOwner};

use super::{PollProvider, invalid};
use crate::ipc::{CommandError, ErrorCode};

// GitHub orders oldest first. Linear returns oldest first with last/before.
const GITHUB: &str = "query TauminusLocalIssues($owner: String!, $repo: String!, $first: Int, $last: Int, $cursor: String) {
  viewer { id }
  source: repository(owner: $owner, name: $repo) {
    id
    issues(orderBy: {field: CREATED_AT, direction: ASC}, first: $first, last: $last, after: $cursor) {
      edges { cursor node { number actor: author { ... on User { id } } } }
    }
  }
}";
const LINEAR: &str =
    "query TauminusLocalIssues($project: String!, $first: Int, $last: Int, $cursor: String) {
  viewer { id }
  source: project(id: $project) {
    id
    issues(orderBy: createdAt, first: $first, last: $last, before: $cursor) {
      edges { cursor node { identifier actor: creator { id } } }
    }
  }
}";
const PAGE: usize = 25;

pub(super) fn check_source(provider: PollProvider, source: &str) -> Result<(), CommandError> {
    let valid = match provider {
        PollProvider::Github => source.split_once('/').is_some_and(|(owner, repo)| {
            GithubOwner::parse(owner).is_some()
                && !matches!(repo, "" | "." | "..")
                && repo.len() <= 100
                && repo
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        }),
        PollProvider::Linear => {
            source.len() == 36
                && source.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
        }
    };
    valid
        .then_some(())
        .ok_or_else(|| invalid("Enter a GitHub owner/repository or a Linear project UUID."))
}

#[derive(Deserialize)]
struct Envelope {
    data: Data,
    #[serde(default)]
    errors: Vec<Value>,
}
#[derive(Deserialize)]
struct Data {
    viewer: Identity,
    source: Source,
}
#[derive(Deserialize)]
struct Identity {
    id: String,
}
#[derive(Deserialize)]
struct Source {
    id: String,
    issues: Connection,
}
#[derive(Deserialize)]
struct Connection {
    edges: Vec<Edge>,
}
#[derive(Deserialize)]
struct Edge {
    cursor: String,
    node: Node,
}
#[derive(Deserialize)]
struct Node {
    number: Option<u64>,
    identifier: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    actor: Option<Actor>,
}
#[derive(Deserialize)]
struct Actor {
    id: Option<String>,
}

pub(super) struct Issue {
    pub cursor: String,
    pub label: String,
    pub actor: Option<String>,
}
pub(super) struct Page {
    pub viewer: String,
    pub source_id: String,
    pub issues: Vec<Issue>,
}

impl PollProvider {
    fn request(
        self,
        source: &str,
        cursor: Option<&str>,
        baseline: bool,
    ) -> Result<ExecRequest, CommandError> {
        check_source(self, source)?;
        let request = match self {
            Self::Github => {
                let (owner, repo) = source
                    .split_once('/')
                    .ok_or_else(|| invalid("Enter a GitHub owner/repository."))?;
                let vars = json!({"owner":owner, "repo":repo, "cursor":cursor,
                    "first":(!baseline).then_some(PAGE), "last":baseline.then_some(1)});
                let mut req = ExecRequest::new(
                    [
                        "gh",
                        "api",
                        "--hostname",
                        "github.com",
                        "graphql",
                        "--input",
                        "-",
                    ]
                    .map(String::from)
                    .to_vec(),
                );
                req.stdin = Some(
                    json!({"query":GITHUB, "variables":vars})
                        .to_string()
                        .into_bytes(),
                );
                req.env.push(("GH_PROMPT_DISABLED".into(), "1".into()));
                req
            }
            Self::Linear => {
                let vars = json!({"project":source,"cursor":cursor,
                    "first":baseline.then_some(1), "last":(!baseline).then_some(PAGE)});
                let mut req = ExecRequest::new(vec![
                    "linear".into(),
                    "api".into(),
                    LINEAR.into(),
                    "--variables-json".into(),
                    vars.to_string(),
                ]);
                req.env.push((
                    "LINEAR_GRAPHQL_ENDPOINT".into(),
                    "https://api.linear.app/graphql".into(),
                ));
                req
            }
        };
        Ok(request.limited(128 * 1024, Duration::from_secs(20)))
    }

    pub(super) async fn read(
        self,
        exec: &dyn HostExec,
        source: &str,
        cursor: Option<&str>,
        baseline: bool,
    ) -> Result<Page, CommandError> {
        let unavailable = || {
            CommandError::new(
                ErrorCode::Unavailable,
                match self {
                    Self::Github => {
                        "Could not read the GitHub repository. Check gh sign-in and repository access."
                    }
                    Self::Linear => {
                        "Could not read the Linear project. Check linear sign-in and project access."
                    }
                },
            )
        };
        let request = self.request(source, cursor, baseline)?;
        let output = exec
            .run(&HostRef::Local, request)
            .await
            .map_err(|_| unavailable())?;
        if output.code != Some(0) || output.truncated || output.stopped_at_cap {
            return Err(unavailable());
        }
        let reply: Envelope = serde_json::from_slice(&output.stdout).map_err(|_| unavailable())?;
        let Data {
            viewer,
            source: result,
        } = reply.data;
        let token = |s: &str, cap| {
            !s.is_empty() && s.len() <= cap && s.bytes().all(|b| b.is_ascii_graphic())
        };
        if !reply.errors.is_empty()
            || !token(&viewer.id, 128)
            || !token(&result.id, 128)
            || (self == Self::Linear && !result.id.eq_ignore_ascii_case(source))
            || result.issues.edges.len() > if baseline { 1 } else { PAGE }
        {
            return Err(unavailable());
        }
        let mut seen = HashSet::new();
        let mut issues = Vec::new();
        for edge in result.issues.edges {
            if !token(&edge.cursor, 1024)
                || Some(edge.cursor.as_str()) == cursor
                || !seen.insert(edge.cursor.clone())
            {
                return Err(unavailable());
            }
            let label = match self {
                Self::Github => format!(
                    "{source}#{}",
                    edge.node
                        .number
                        .filter(|n| *n > 0)
                        .ok_or_else(unavailable)?
                ),
                Self::Linear => edge
                    .node
                    .identifier
                    .filter(|id| {
                        id.split_once('-').is_some_and(|(team, n)| {
                            !team.is_empty()
                                && team.len() <= 32
                                && team.bytes().all(|b| b.is_ascii_alphanumeric())
                                && !n.is_empty()
                                && n.len() <= 19
                                && !n.starts_with('0')
                                && n.bytes().all(|b| b.is_ascii_digit())
                        })
                    })
                    .ok_or_else(unavailable)?,
            };
            issues.push(Issue {
                label,
                cursor: edge.cursor,
                actor: edge.node.actor.and_then(|actor| actor.id),
            });
        }
        Ok(Page {
            viewer: viewer.id,
            source_id: result.id,
            issues,
        })
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn read_only_requests_reach_the_users_local_cli_processes() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let local = tauminus_pty::LocalHost::new();
    for (provider, name, source, check) in [
        (
            PollProvider::Github,
            "gh",
            "org/work",
            r#"
[ "$#" = 6 ] && [ "$1" = api ] && [ "$2" = --hostname ] && [ "$3" = github.com ] && [ "$4" = graphql ] && [ "$5" = --input ] && [ "$6" = - ] || exit 1
[ "$GH_PROMPT_DISABLED" = 1 ]
case "$(/bin/cat)" in *'query TauminusLocalIssues'*'"repo":"work"'*) ;; *) exit 1 ;; esac
"#,
        ),
        (
            PollProvider::Linear,
            "linear",
            "12345678-1234-4234-8234-123456789abc",
            r#"
[ "$#" = 4 ] && [ "$1" = api ] && [ "$3" = --variables-json ] || exit 1
[ "$LINEAR_GRAPHQL_ENDPOINT" = https://api.linear.app/graphql ]
case "$2" in 'query TauminusLocalIssues'*) ;; *) exit 1 ;; esac
case "$4" in *'"project":"12345678-1234-4234-8234-123456789abc"'*) ;; *) exit 1 ;; esac
"#,
        ),
    ] {
        let cli = dir.path().join(name);
        std::fs::write(
            &cli,
            format!("#!/bin/sh\nset -eu\n{check}\nprintf received"),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut request = provider.request(source, None, true).unwrap();
        request
            .env
            .push(("PATH".into(), dir.path().to_str().unwrap().into()));
        let output = local.run(&HostRef::Local, request).await.unwrap();
        assert_eq!(
            (output.code, output.stdout.as_slice()),
            (Some(0), b"received".as_slice()),
            "{name}"
        );
    }
}
