// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether a holder started by a sign-in over SSH outlives it. systemd-logind
//! can be told to end everything of a user who signs out. What runs under
//! the user's own service manager is spared if the user "lingers".

/// Where a holder has to run to stay.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stay {
    /// Where the sign-in put it.
    Here,
    /// In a scope of the user's service manager.
    Scope,
    /// The same if there is such a manager, else where the app is.
    Apart,
    /// Nowhere: it would end with the connection.
    Nowhere,
}

/// What to say when there is no place for it.
pub(super) const NOWHERE: &str = "this host ends everything a user runs when they sign out (KillUserProcesses in logind.conf), and lingering is off for this user";

/// Reads what `busctl` said: the manager's `KillUserProcesses`,
/// `KillOnlyUsers` and `KillExcludeUsers`, a line each, and the user's `Name`
/// and `Linger`. An answer nobody can read leaves things as most systems
/// have them, where nothing is ended.
fn read(manager: &str, user: &str) -> Stay {
    let mut manager = manager.lines();
    if manager.next().map(str::trim) != Some("b true") {
        return Stay::Here;
    }
    let mut user = user.lines();
    let name = user.next().and_then(|line| line.trim().strip_prefix("s "));
    let mut named = || {
        let line = manager.next().unwrap_or_default();
        // `as 2 "one" "two"`
        let names = line.split_whitespace().skip(2);
        (
            names.clone().count(),
            names.map(Some).any(|one| one == name),
        )
    };
    let (only, among) = named();
    let (_, spared) = named();
    if spared || (only > 0 && !among) {
        return Stay::Here;
    }
    if user.next().map(str::trim) == Some("b true") {
        Stay::Scope
    } else {
        Stay::Nowhere
    }
}

/// Looks at how this process was started. Nothing to find without systemd.
pub(super) fn look() -> Stay {
    const MANAGER: &str = "/org/freedesktop/login1";
    let groups = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    if std::env::var_os("SSH_CONNECTION").is_none() {
        // The user's own computer: closing the app is no signing out. But
        // what runs out of memory there ends with all of its control group,
        // and that must not be the app with every session it keeps.
        return apart(&groups, &runtime_folder());
    }
    if !in_session(&groups) {
        return Stay::Here;
    }
    let manager = ask(
        MANAGER,
        "org.freedesktop.login1.Manager",
        &["KillUserProcesses", "KillOnlyUsers", "KillExcludeUsers"],
    );
    if !manager.starts_with("b true") {
        return Stay::Here;
    }
    let user = format!("{MANAGER}/user/_{}", nix::unistd::getuid());
    let user = ask(&user, "org.freedesktop.login1.User", &["Name", "Linger"]);
    read(&manager, &user)
}

/// Where the user's service manager listens. The app starts this without an
/// environment.
pub(super) fn runtime_folder() -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(
        || format!("/run/user/{}", nix::unistd::getuid()).into(),
        Into::into,
    )
}

/// Whether the user's service manager runs the app and can be asked for a
/// scope. An app that belongs to the sign-in itself stays there: the manager
/// would end with the sign-in, and the sign-in ends no process by itself.
fn apart(groups: &str, runtime: &std::path::Path) -> Stay {
    let managed = groups.lines().any(|line| {
        let mut parts = line.split('/');
        parts.any(|part| part.starts_with("user@") && part.strip_suffix(".service").is_some())
    });
    if managed && runtime.join("systemd/private").exists() {
        Stay::Apart
    } else {
        Stay::Here
    }
}

/// Whether logind made a scope for this sign-in, which it can end.
fn in_session(groups: &str) -> bool {
    groups.lines().any(|line| {
        let mut parts = line.split('/');
        parts.any(|part| part.starts_with("session-") && part.strip_suffix(".scope").is_some())
    })
}

#[expect(
    clippy::disallowed_methods,
    reason = "this process does nothing else, and the question has a time limit"
)]
fn ask(object: &str, interface: &str, properties: &[&str]) -> String {
    let answer = std::process::Command::new("busctl")
        .args(["--system", "--timeout=3", "get-property"])
        .args(["org.freedesktop.login1", object, interface])
        .args(properties)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let answer = answer.map(|answer| answer.stdout).unwrap_or_default();
    String::from_utf8_lossy(&answer).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_sign_in_that_logind_ends_needs_another_place() {
        let me = |linger| format!("s \"me\"\nb {linger}\n");
        let on = "b true\nas 0\nas 1 \"root\"\n";
        assert_eq!(read(on, &me(false)), Stay::Nowhere);
        assert_eq!(read(on, &me(true)), Stay::Scope);
        assert_eq!(read("b false\nas 0\nas 0\n", &me(false)), Stay::Here);
        // Lists of users: only these, or all but these.
        let some = "b true\nas 2 \"you\" \"me\"\nas 0\n";
        assert_eq!(read(some, &me(false)), Stay::Nowhere);
        assert_eq!(read("b true\nas 1 \"you\"\nas 0\n", &me(false)), Stay::Here);
        assert_eq!(read("b true\nas 0\nas 1 \"me\"\n", &me(false)), Stay::Here);
        // No systemd, or one that says something else.
        for none in ["", "b\n", "Failed to connect"] {
            assert_eq!(read(none, ""), Stay::Here);
        }
        assert_eq!(read("b true\n", ""), Stay::Nowhere);
    }

    #[test]
    fn a_session_scope_is_found_in_both_versions_of_cgroups() {
        let one = "0::/user.slice/user-1000.slice/session-c1.scope\n";
        assert!(in_session(one));
        let old = "2:cpu:/\n1:name=systemd:/user.slice/user-1000.slice/session-3.scope\n0::/\n";
        assert!(in_session(old));
        let service = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/x.scope\n";
        assert!(!in_session(service));
        assert!(!in_session("0::/\n"));
    }

    #[test]
    fn a_session_on_the_users_own_computer_is_apart_where_it_can_be() {
        let name = format!("tauminus-stay-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let unit = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app.scope\n";
        let sign_in = "0::/user.slice/user-1000.slice/session-3.scope\n";
        assert_eq!(apart(unit, &folder), Stay::Here);
        std::fs::create_dir_all(folder.join("systemd")).unwrap();
        std::fs::write(folder.join("systemd/private"), "").unwrap();
        let found = [unit, sign_in, "0::/\n", ""].map(|groups| apart(groups, &folder));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found, [Stay::Apart, Stay::Here, Stay::Here, Stay::Here]);
    }
}
