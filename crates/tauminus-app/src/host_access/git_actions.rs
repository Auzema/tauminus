// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reviewed Git writes on a saved host: a fast-forward of an integration branch
//! and a transport (`ls-remote` or `push`) from a private bare Git directory.
//!
//! Each runs as one exec channel. The connection admits it once, so a busy
//! connection refuses it before the host runs anything. The outer script sets
//! up the reservation or the private directory, then runs the reviewed request
//! in a nested shell with its pins, input and environment unchanged.

use super::{
    BoxFuture, ExecError, ExecOutput, ExecRequest, PIN_FAILURE, SshBoundExec, append_remote_pins,
    encode_remote_command, extended_remote_parts, remote_shell, sh_quote,
};

/// The word the outer script replaces with the private Git directory.
const TRANSPORT_DIR: &str = "@tauminus-transport-dir@";
/// Printed with exit status 123 when a branch reservation could not be released.
/// Status 120 means Git refused to reserve the destination, and 122 that the
/// reservation changed before the update was sent. Neither runs the update.
const RETAINED: &str = "tauminus: Git reservation retained\n";
const RETAINED_STATUS: i32 = 123;

/// Decode the outer script's own leading words, then remove every Git variable of
/// the account. The nested request sets the ones it needs.
const PRELUDE: &str = concat!(
    r#"decode() { v=$(printf "%b_" "$1") || exit 125; v=${v%_}; }; "#,
    r#"names=$(awk 'BEGIN { for (n in ENVIRON) if (n ~ /^GIT_[A-Za-z0-9_]*$/) print n }' </dev/null) || exit 125; "#,
    r#"for n in $names; do unset "$n" || exit 125; done; "#,
);

/// Register the destination branch in a locked worktree without a checkout, hold its
/// HEAD lock through the reviewed update, then release the registration.
/// Git refuses to check out a reserved branch elsewhere, and the HEAD lock keeps the
/// reservation on the branch. The steps mirror the local adapter's reservation.
/// A reftable repository writes `ref: refs/heads/.invalid` in the reservation's `HEAD`
/// file and keeps the real `HEAD` in the worktree's reftable stack: there Git is asked
/// which branch the reservation holds, each time the reservation is verified.
/// The request's pins are checked before anything is registered. From the registration
/// to its release, hangup and termination signals are ignored, so a timeout cannot
/// leave a locked reservation behind.
const MERGE: &str = concat!(
    r#"decode "$1"; root=$v; decode "$2"; common=$v; decode "$3"; dest=$v; shift 3; "#,
    r#"wt() { git --no-replace-objects --no-lazy-fetch -c core.fsmonitor=false -c core.hooksPath=/dev/null "#,
    r#"-c worktree.useRelativePaths=false --no-optional-locks -C . worktree "$@" </dev/null >/dev/null 2>&1; }; "#,
    r#"fid() { stat -L -c '%d:%i' -- "$1" 2>/dev/null || stat -L -f '%d:%i' -- "$1" 2>/dev/null; }; "#,
    r#"gr() { git --no-replace-objects --no-lazy-fetch -c core.fsmonitor=false -c core.hooksPath=/dev/null "#,
    r#"--no-optional-locks -C "$res" "$@" </dev/null 2>/dev/null; }; "#,
    r#"held() { h=$(cat -- "$admin/HEAD" </dev/null) || return 1; test "$h" = "ref: refs/heads/$dest" && return 0; "#,
    r#"test "$h" = "ref: refs/heads/.invalid" && test "$(gr rev-parse --show-ref-format)" = reftable && "#,
    r#"test "$(gr symbolic-ref HEAD)" = "refs/heads/$dest"; }; "#,
    r#"lock=; cleanup() { if test -n "$lock"; then rm -f -- "$lock"; fi; }; "#,
    r#"trap cleanup EXIT; trap 'exit 125' HUP INT TERM; "#,
    r#"made=$(mktemp -d "${TMPDIR:-/tmp}/tm-branch.XXXXXX" </dev/null) || exit 125; "#,
    r#"parent=$(cd -P -- "$made" && pwd -P) || exit 125; chmod 700 "$parent" || exit 125; "#,
    r#"res=$parent/reservation; trap '' HUP INT TERM; "#,
    r#"cd -P -- "$root" || { rmdir -- "$parent"; scope_changed; }; "#,
    r#"if ! test -d "$common/worktrees" || test -L "$common/worktrees"; then "#,
    r#"if test -e "$common/worktrees" || test -L "$common/worktrees"; then rmdir -- "$parent"; scope_changed; fi; fi; "#,
    r#"if ! wt add --lock --no-checkout --no-guess-remote -- "$res" "$dest"; then rmdir -- "$parent"; exit 120; fi; "#,
    r#"retained() { printf 'tauminus: Git reservation retained\n'; exit 123; }; "#,
    r#"link=$(cat -- "$res/.git" </dev/null) || retained; "#,
    r#"case $link in "gitdir: /"*) admin=${link#gitdir: } ;; *) retained ;; esac; "#,
    r#"rid=$(fid "$res") && aid=$(fid "$admin") || retained; "#,
    r#"verify() { test "$(fid "$res")" = "$rid" && test "$(fid "$admin")" = "$aid" && "#,
    r#"test "$(cat -- "$res/.git" </dev/null)" = "$link" && "#,
    r#"held && "#,
    r#"back=$(cat -- "$admin/gitdir" </dev/null) && test "$back" = "$res/.git" && "#,
    r#"! test -L "$common/worktrees" && "#,
    r#"test "$(cd -P -- "$admin/.." && pwd -P)" = "$(cd -P -- "$common/worktrees" && pwd -P)"; }; "#,
    r#"release() { verify || return 1; if test -n "$lock"; then rm -f -- "$lock" || return 1; lock=; fi; "#,
    r#"wt unlock -- "$res" || return 1; test "$(ls -A -- "$res")" = .git || return 1; "#,
    r#"mv -- "$res/.git" "$parent/registration.git" || return 1; "#,
    r#"if ! rmdir -- "$res"; then mv -- "$parent/registration.git" "$res/.git"; return 1; fi; "#,
    r#"if ! wt remove -- "$res"; then mkdir -- "$res" && mv -- "$parent/registration.git" "$res/.git"; return 1; fi; "#,
    r#"rm -f -- "$parent/registration.git" && rmdir -- "$parent"; }; "#,
    r#"refuse() { release || retained; exit 122; }; "#,
    r#"verify || refuse; "#,
    r#"if ! test -e "$admin/HEAD.lock" && ! test -L "$admin/HEAD.lock" && (set -C; : >"$admin/HEAD.lock") 2>/dev/null; "#,
    r#"then lock=$admin/HEAD.lock; else refuse; fi; "#,
    r#"verify || refuse; "#,
    r#"sh -c "$inner" sh "$@"; status=$?; "#,
    r#"release || retained; exit "$status""#,
);

/// Create a private bare Git directory whose only content is the selected source's
/// object database, then run the reviewed transport request with it.
const TRANSPORT: &str = concat!(
    r#"decode "$1"; common=$v; decode "$2"; format=$v; shift 2; "#,
    r#"t=; trap 'if test -n "$t"; then rm -rf -- "$t"; fi' EXIT; trap 'exit 125' HUP INT TERM; "#,
    r#"made=$(mktemp -d "${TMPDIR:-/tmp}/tm-transport.XXXXXX" </dev/null) || exit 125; t=$made; "#,
    r#"t=$(cd -P -- "$made" && pwd -P) || { t=$made; exit 125; }; "#,
    r#"case $t in /*) ;; *) exit 125 ;; esac; case $t in *\\*) exit 125 ;; esac; "#,
    r#"chmod 700 "$t" && mkdir -- "$t/refs" && printf 'ref: refs/heads/unused\n' >"$t/HEAD" || exit 125; "#,
    r#"if test "$format" = sha256; then "#,
    r#"printf '[core]\n\trepositoryformatversion = 1\n\tbare = true\n[extensions]\n\tobjectformat = sha256\n'; "#,
    r#"else printf '[core]\n\trepositoryformatversion = 0\n\tbare = true\n'; fi >"$t/config" || exit 125; "#,
    r#"chmod 444 "$t/HEAD" "$t/config" || exit 125; "#,
    r#"if test -e "$common/objects" || test -L "$common/objects"; then "#,
    r#"test -d "$common/objects" && ln -s -- "$common/objects" "$t/objects" || exit 125; fi; "#,
);

/// The form a word has after the login shell: each byte as an octal escape.
fn encoded(word: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(word.len() * 5);
    for byte in word.bytes() {
        let _ = write!(out, "\\0{byte:03o}");
    }
    out
}

fn wrapped(request: &ExecRequest, body: &str, leading: Vec<String>) -> Result<String, ExecError> {
    let (inner, words) = extended_remote_parts(request)?;
    let script = format!("inner={}; {PRELUDE}{body}", sh_quote(&inner));
    let mut all = leading;
    all.extend(words);
    encode_remote_command(remote_shell(request, false), &script, all, request)
}

/// The argument after `-C` in a Git request: the checkout the command runs in.
fn checkout_of(request: &ExecRequest) -> Result<String, ExecError> {
    request
        .argv
        .iter()
        .position(|arg| arg == "-C")
        .and_then(|index| request.argv.get(index + 1))
        .cloned()
        .ok_or_else(|| ExecError::Spawn("Missing Git checkout".into()))
}

pub(super) fn merge_command(
    request: &ExecRequest,
    common: &str,
    destination: &str,
) -> Result<String, ExecError> {
    if request.stdin.is_none() || !request.atomic_stdin {
        return Err(ExecError::Spawn("invalid reviewed merge request".into()));
    }
    let root = checkout_of(request)?;
    // Check the reviewed checkout's pins in the outer shell, before Git registers
    // anything. The nested request checks them again before its update.
    let mut pins = String::new();
    let mut leading = Vec::new();
    append_remote_pins(
        &mut pins,
        &mut leading,
        request.pins.iter().chain(&request.dispatch_pins),
    )?;
    let pins = pins.replace("p=$1; shift; ", r#"decode "$1"; p=$v; shift; "#);
    let body =
        format!("scope_changed() {{ printf '%s' '{PIN_FAILURE}'; exit 124; }}; {pins}{MERGE}");
    leading.extend([root, common.to_owned(), destination.to_owned()]);
    wrapped(request, &body, leading)
}

pub(super) fn transport_command(
    request: &ExecRequest,
    common: &str,
    sha256: bool,
) -> Result<String, ExecError> {
    if request.argv.first().map(String::as_str) != Some("git") {
        return Err(ExecError::Spawn("invalid Git transport request".into()));
    }
    let mut request = request.clone();
    request.argv.splice(
        1..1,
        [
            "--git-dir".to_owned(),
            TRANSPORT_DIR.to_owned(),
            "-C".to_owned(),
            TRANSPORT_DIR.to_owned(),
        ],
    );
    let body = format!(
        r#"{TRANSPORT}n=$#; for w do if test "$w" = '{}'; then w=$t; fi; set -- "$@" "$w"; done; shift "$n"; sh -c "$inner" sh "$@"; exit $?"#,
        encoded(TRANSPORT_DIR)
    );
    let format = if sha256 { "sha256" } else { "sha1" };
    wrapped(&request, &body, vec![common.to_owned(), format.to_owned()])
}

impl SshBoundExec {
    pub(super) fn git_branch_merge(
        &self,
        request: ExecRequest,
        common: String,
        destination: String,
        dispatch: Option<crate::ports::LocalSetupDispatch>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            let command = merge_command(&request, &common, &destination)?;
            let output = self
                .run_command(request, command, None, dispatch, None)
                .await?;
            if output.code == Some(RETAINED_STATUS) && output.stdout.ends_with(RETAINED.as_bytes())
            {
                return Err(ExecError::Unresolved(
                    "Git could not confirm the operation. Inspect the retained reservation worktree in the host's temporary folder."
                        .into(),
                ));
            }
            Ok(output)
        })
    }

    pub(super) fn git_transport(
        &self,
        request: ExecRequest,
        common: String,
        sha256: bool,
        dispatch: Option<crate::ports::LocalSetupDispatch>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            let command = transport_command(&request, &common, sha256)?;
            self.run_command(request, command, None, dispatch, None)
                .await
        })
    }
}
