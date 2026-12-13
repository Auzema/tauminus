// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where a copied agent CLI token lands on a host, and what a token and a
//! listed user name may hold (spec 27-R9, ADR 0038).
//!
//! The token stays in the vault. A copy writes one new file under the
//! account's home that the CLI reads when it starts. It never goes into an
//! agent session's environment (ADR 0038, "What agents never get") or onto a
//! command line. A CLI without such a file cannot take a copy.

use crate::agent_launch::AgentCli;

/// Longest token a copy writes.
pub const MAX_TOKEN_BYTES: usize = 4096;
/// Longest user name the confirmation shows.
pub const MAX_USER_BYTES: usize = 64;
/// User names the confirmation shows; the rest are counted.
pub const MAX_LISTED_USERS: usize = 20;

/// How the token is written into the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenFormat {
    /// `{"OPENAI_API_KEY":"<token>"}`, as `codex login --with-api-key` writes it.
    CodexAuth,
    /// One `NAME=<token>` line of a dotenv file.
    DotEnv(&'static str),
}

/// The file a CLI reads its token from, under the account's home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenDestination {
    /// Created with mode 0700 when missing.
    pub folder: &'static str,
    /// Created with mode 0600. An existing file is never replaced.
    pub file: &'static str,
    pub format: TokenFormat,
}

impl TokenDestination {
    /// `None` for a CLI that reads its token from no file Tauminus can create
    /// without editing the CLI's own settings. O(1).
    #[must_use]
    pub fn for_cli(cli: AgentCli) -> Option<Self> {
        match cli {
            AgentCli::Codex => Some(Self {
                folder: ".codex",
                file: "auth.json",
                format: TokenFormat::CodexAuth,
            }),
            AgentCli::GeminiCli => Some(Self {
                folder: ".gemini",
                file: ".env",
                format: TokenFormat::DotEnv("GEMINI_API_KEY"),
            }),
            AgentCli::ClaudeCode
            | AgentCli::OpenCode
            | AgentCli::Antigravity
            | AgentCli::Custom => None,
        }
    }

    /// The path as the confirmation shows it, such as `~/.codex/auth.json`.
    #[must_use]
    pub fn display(&self) -> String {
        format!("~/{}/{}", self.folder, self.file)
    }

    /// The bytes before and after the token in the file.
    #[must_use]
    pub fn frame(&self) -> (String, &'static str) {
        match self.format {
            TokenFormat::CodexAuth => ("{\"OPENAI_API_KEY\":\"".to_owned(), "\"}\n"),
            TokenFormat::DotEnv(name) => (format!("{name}="), "\n"),
        }
    }
}

/// Whether `text` can be written as a token: 1 to [`MAX_TOKEN_BYTES`]
/// printable ASCII bytes with no space, quote, backslash or `$`, so it stays
/// one literal word in JSON and dotenv without escaping. O(n).
#[must_use]
pub fn is_token_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_TOKEN_BYTES
        && text
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\'' | b'\\' | b'$' | b'`'))
}

/// Whether a user name a host listed may be shown as it is: 1 to
/// [`MAX_USER_BYTES`] letters, digits, `.`, `_`, `-`, `@` or `$`. Other names
/// are counted, not shown. O(n).
#[must_use]
pub fn is_shown_user(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_USER_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@' | b'$'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clis_with_a_token_file_take_a_copy() {
        assert_eq!(
            TokenDestination::for_cli(AgentCli::Codex).map(|d| d.display()),
            Some("~/.codex/auth.json".to_owned())
        );
        assert_eq!(
            TokenDestination::for_cli(AgentCli::GeminiCli).map(|d| d.display()),
            Some("~/.gemini/.env".to_owned())
        );
        for cli in [AgentCli::ClaudeCode, AgentCli::OpenCode, AgentCli::Custom] {
            assert_eq!(TokenDestination::for_cli(cli), None, "{cli}");
        }
    }

    #[test]
    fn the_frame_puts_the_token_in_one_literal_word() {
        let codex = TokenDestination::for_cli(AgentCli::Codex).unwrap().frame();
        assert_eq!(
            format!("{}sk-1{}", codex.0, codex.1),
            "{\"OPENAI_API_KEY\":\"sk-1\"}\n"
        );
        let gemini = TokenDestination::for_cli(AgentCli::GeminiCli)
            .unwrap()
            .frame();
        assert_eq!(
            format!("{}g-1{}", gemini.0, gemini.1),
            "GEMINI_API_KEY=g-1\n"
        );
    }

    #[test]
    fn a_token_is_one_word_that_needs_no_escaping() {
        assert!(is_token_text("sk-proj_ABC.def/+=~"));
        assert!(is_token_text(&"a".repeat(MAX_TOKEN_BYTES)));
        for bad in [
            "",
            "two words",
            "line\nbreak",
            "quote\"",
            "single'",
            "back\\slash",
            "$HOME",
            "`id`",
            "caf\u{e9}",
        ] {
            assert!(!is_token_text(bad), "{bad:?}");
        }
        assert!(!is_token_text(&"a".repeat(MAX_TOKEN_BYTES + 1)));
    }

    #[test]
    fn only_plain_user_names_are_shown() {
        assert!(is_shown_user("alice"));
        assert!(is_shown_user("svc-build.2@corp$"));
        for bad in ["", "a b", "x\u{1b}[31m", "\u{202e}moc", "a:b", "a/b"] {
            assert!(!is_shown_user(bad), "{bad:?}");
        }
        assert!(!is_shown_user(&"u".repeat(MAX_USER_BYTES + 1)));
    }
}
