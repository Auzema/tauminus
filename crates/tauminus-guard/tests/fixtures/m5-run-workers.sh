#!/bin/bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu

expect_denied() {
    local status=0
    "$@" || status=$?
    test "$status" -eq 2
}

expect_unconfirmed_worktree() {
    local name=$1 status=0 message
    message=$(tauminus worktree "$name" skip-setup 2>&1) || status=$?
    test "$status" -eq 4
    [[ "$message" == *"git branch --list task/$name"* && "$message" == *'git worktree list'* ]]
}

case "$TAUMINUS_AGENT_CLI" in
    claude-code)
        # Wait for the desktop to register the parent before its first public request.
        for ((i=0; i<2000; i++)); do
            if test -f receiver-ready; then break; fi
            sleep 0.02
        done
        test -f receiver-ready
        tauminus worktree public-setup setup
        tauminus worktree public-skip skip-setup
        status=0
        message=$(tauminus worktree public-partial setup 2>&1) || status=$?
        test "$status" -eq 3
        [[ "$message" == *"task/public-partial was created. Setup did not finish"* ]]
        [[ "$message" == *'git worktree list'* && "$message" != *'private-setup-detail'* ]]
        git worktree list | grep -F '[task/public-partial]' >/dev/null
        expect_unconfirmed_worktree public-unconfirmed
        git worktree list | grep -F '[task/public-unconfirmed]' >/dev/null
        git branch task/public-existing
        expect_denied tauminus worktree public-existing skip-setup
        git show-ref --verify --quiet refs/heads/task/public-existing
        (
            trap 'chmod 700 ..' EXIT
            chmod 500 ..
            expect_unconfirmed_worktree public-residue
        )
        git show-ref --verify --quiet refs/heads/task/public-residue
        test ! -e ../project-task-public-residue
        worktrees=$(git worktree list --porcelain)
        [[ "$worktrees" != *'branch refs/heads/task/public-residue'* ]]
        for _ in 1 2 3 4 5; do
            tauminus worker codex supervised
        done
        expect_denied tauminus worker codex full-access
        : > parent-denied
        ;;
    codex)
        test -x ./fixture-tauminus
        expect_denied ./fixture-tauminus worker codex supervised
        printf '%s\n' "$$" > "worker-$TAUMINUS_AGENT.tmp"
        mv "worker-$TAUMINUS_AGENT.tmp" "worker-$TAUMINUS_AGENT"
        ;;
    *) exit 1 ;;
esac

# Keep the original process and argv observable until the test closes its private tmux server.
IFS= read -r -t 210 _ || :
