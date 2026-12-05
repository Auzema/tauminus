// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Alpine and any multicall layout (`BusyBox`, toybox, uutils coreutils) are manual only (ADR 0043,
//! amended): the layouts multiply the trust surface of the privileged recovery, so the plan runs
//! nothing, names the reason and shows the manual command.

use super::*;

const ALPINE: &str = "uid\t0\t\nuser\troot\t\nos\tLinux\t\nmanager\tapk\t/sbin/apk\ntool\tenv\t/usr/bin/env\ntool\tsh\t/usr/bin/bash\ntool\tps\t/usr/bin/ps\ntool\tawk\t/usr/bin/mawk\ntool\tid\t/usr/bin/id\ntool\tmkfifo\t/usr/bin/mkfifo\ntool\trm\t/usr/bin/rm\npathdirs\t/usr/bin:/bin:/usr/sbin:/sbin\t\nsudo\tnone\t\n";

/// The read of a host whose basic tools are applets of one binary: nothing but the account and
/// the fact that the layout is multicall.
const MULTICALL: &str = "manager\tapk\t/sbin/apk\nmulticall\tbusybox\t\nbootstrap\tbad\t\nuid\t65534\t\nuser\tunknown\t\nos\tOther\t\nsudo\tnone\t\n";

#[tokio::test]
async fn a_host_whose_only_manager_is_apk_gets_the_manual_command_and_nothing_runs() {
    for (name, facts) in [
        ("root", ALPINE.to_owned()),
        (
            "a user with a passwordless sudo",
            ALPINE.replace("uid\t0", "uid\t1000").replace(
                "sudo\tnone",
                "tool\tsudo\t/usr/bin/sudo\ntool\ttrue\t/usr/bin/true\nsudo\tyes",
            ),
        ),
    ] {
        let r = rig(&facts).checked().await;
        let before = locked(&r.host.seen).len();
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.refusal, Refusal::AlpineManual, "{name}");
        assert_eq!(
            refused.manual.as_deref(),
            Some("sudo apk add tmux"),
            "{name}"
        );
        assert!(refused.refusal.message().contains("Alpine"), "{name}");
        // Planning sent the read of the host and no command of the manager.
        let after: Vec<Seen> = locked(&r.host.seen)[before..].to_vec();
        assert_eq!(after, vec![Seen::Facts], "{name}");
        assert_eq!(r.host.steps_run().len(), 0, "{name}");
        assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle, "{name}");
    }
}

#[tokio::test]
async fn a_multicall_host_gets_the_manual_way_and_nothing_runs() {
    let r = rig(MULTICALL).checked().await;
    let before = locked(&r.host.seen).len();
    let refused = r.plan().await.unwrap_err();
    assert_eq!(refused.refusal, Refusal::AlpineManual);
    // The refusal names the manager the read kept before it stopped, so the command is exact.
    assert_eq!(refused.manual.as_deref(), Some("sudo apk add tmux"));
    let after: Vec<Seen> = locked(&r.host.seen)[before..].to_vec();
    assert_eq!(after, vec![Seen::Facts]);
    assert_eq!(r.host.steps_run().len(), 0);
}

const FREEBSD: &str = "uid\t1000\t\nuser\tdeploy\t\nos\tFreeBSD\t\nmanager\tpkg\t/usr/sbin/pkg\ntool\tsudo\t/usr/local/bin/sudo\ntool\tenv\t/usr/bin/env\ntool\ttrue\t/usr/bin/true\nsudo\tyes\t\n";

/// FreeBSD is manual only (ADR 0043, amended): the refusal shows the exact command, planning sends
/// only the read of the host, and no install runs.
#[tokio::test]
async fn a_freebsd_host_gets_the_manual_command_and_nothing_runs() {
    for (name, facts) in [
        ("with a working read", FREEBSD.to_owned()),
        (
            "when the read stopped at its bootstrap",
            "manager\tpkg\t/usr/sbin/pkg\nbootstrap\tbad\t\nuid\t65534\t\nuser\tunknown\t\nos\tOther\t\nsudo\tnone\t\n".to_owned(),
        ),
    ] {
        let r = rig(&facts).checked().await;
        let before = locked(&r.host.seen).len();
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.manual.as_deref(), Some("sudo pkg install tmux"), "{name}");
        if name == "with a working read" {
            assert_eq!(refused.refusal, Refusal::FreebsdManual, "{name}");
            assert!(refused.refusal.message().contains("FreeBSD"), "{name}");
        }
        let after: Vec<Seen> = locked(&r.host.seen)[before..].to_vec();
        assert_eq!(after, vec![Seen::Facts], "{name}");
        assert_eq!(r.host.steps_run().len(), 0, "{name}");
        assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle, "{name}");
    }
}

/// A host without `/usr/bin/env` or `/bin/sh` (the launcher exits 126 or 127) is one the read cannot
/// serve: the plan is refused as no method, with the manual way, and nothing else is sent.
#[tokio::test]
async fn a_host_without_the_absolute_launchers_fails_closed_with_the_manual_way() {
    for code in ["126", "127"] {
        let r = rig(&format!("exit:{code}")).checked().await;
        let before = locked(&r.host.seen).len();
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.refusal, Refusal::NoMethod, "{code}");
        assert_eq!(refused.manual.as_deref(), Some(MANUAL_GENERIC), "{code}");
        assert_eq!(locked(&r.host.seen)[before..].to_vec(), vec![Seen::Facts]);
        assert_eq!(r.host.steps_run().len(), 0, "{code}");
    }
}
