// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[test]
#[expect(
    clippy::used_underscore_binding,
    reason = "The test copies the lock descriptor that the book only holds to keep it locked"
)]
fn releasing_azure_admission_unlocks_even_while_a_descriptor_copy_exists() {
    let dir = tempfile::tempdir().unwrap();
    let book = Book::open(dir.path()).unwrap();
    let _inherited = book._lock.0.try_clone().unwrap();
    assert!(Book::open(dir.path()).is_err());
    drop(book);
    Book::open(dir.path()).unwrap();
}

#[cfg(unix)]
fn ask() -> AzureAsk {
    AzureAsk {
        scope: ipc::AzureScope {
            subscription: "11111111-2222-3333-4444-555555555555".into(),
            group: "rg".into(),
            lab: "lab".into(),
        },
        project: "project-a".into(),
        checkout: Some("/checkout-a".into()),
        image: "Canonical:ubuntu:server:latest".into(),
        size: "Standard_B2s".into(),
        network: "labnet".into(),
        subnet: "workers".into(),
        login: "worker".into(),
        public_key:
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9"
                .into(),
        ttl_hours: 1,
    }
}

#[cfg(unix)]
mod scope_changes {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    const FIRST: &str = "11111111-2222-3333-4444-aaaaaaaaaaaa";
    const SECOND: &str = "11111111-2222-3333-4444-bbbbbbbbbbbb";
    fn fixture(root: &Path) -> Azure {
        let cli = root.join("az");
        fs::write(&cli,r#"#!/usr/bin/env python3
import json,pathlib,sys
root=pathlib.Path(__file__).parent
a=sys.argv[1:]
arg=lambda name: a[a.index(name)+1]
sub=arg('--subscription')
prefix=f'/subscriptions/{sub}/resourceGroups/rg/providers/Microsoft.DevTestLab/labs/'
identity=(root/'identity').read_text()
if a[:2]==['lab','show']:
    print(json.dumps(dict(id=prefix+arg('--name'),location='eastus',uniqueIdentifier=identity)))
elif a[:3]==['lab','vm','list']:
    assert '--all' in a
    name=arg('--lab-name')
    marker=root/'replace-git-during-inventory'
    if marker.exists():
        marker.unlink()
        git=root/'checkout'/'.git'
        git.rename(root/'approved-git')
        git.mkdir()
    if name=='lab':
        mode=(root/'old').read_text()
        if mode=='failed':sys.exit(1)
        if mode=='partial':print('[{"tags":{"tauminusManaged":"worktree-v1"}}]');sys.exit()
        if mode=='untagged':print(json.dumps([{'id':prefix+'lab/virtualMachines/tm-'+(root/'token').read_text(),'tags':{}}]));sys.exit()
    print('[]')
elif a[:2]==['resource','show']:
    assert arg('--ids')==prefix+'lab/virtualMachines/tm-'+(root/'token').read_text()
    assert arg('--api-version')=='2018-09-15'
    mode=(root/'old').read_text()
    if mode=='lookup-failed':print('ERROR: (AuthorizationFailed) No access',file=sys.stderr);sys.exit(1)
    if mode=='still-exists':print(json.dumps({'id':arg('--ids')}));sys.exit()
    print('ERROR: (ResourceNotFound) The requested resource was not found.',file=sys.stderr);sys.exit(1)
elif a[:3]==['rest','--method','post']:
    url=arg('--url');body=json.loads(arg('--body'))
    (root/'posts').open('a').write(url+'\n')
    row=dict(id=url.split('/createEnvironment?')[0].split('https://management.azure.com')[1]+'/virtualMachines/'+body['name'],
      name=body['name'],tags=body['tags'],expirationDate=body['properties']['expirationDate'],uniqueIdentifier='11111111-2222-3333-4444-cccccccccccc')
    (root/'receipt').write_text(json.dumps(row))
elif a[:3]==['lab','vm','show']:
    print((root/'receipt').read_text())
else:sys.exit(2)
"#).unwrap();
        fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(root.join("identity"), FIRST).unwrap();
        Azure::new(
            root,
            Clis::in_dirs(vec![root.into()], std::time::Duration::from_secs(4)),
        )
    }
    #[tokio::test]
    async fn a_completed_old_lab_reservation_requires_verified_absence_in_that_lab() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let state = fixture(root);
        let checkout = root.join("checkout-a");
        fs::create_dir(&checkout).unwrap();
        let path = checkout.as_path();
        let form = ask();
        let old = form.request(path, now().unwrap()).unwrap();
        fs::write(root.join("token"), &old.token).unwrap();
        let mut book = Book::open(&state.directories.azure).unwrap();
        book.rows.push(Reservation {
            request: old.clone(),
            folder: path.into(),
            directory: None,
            identity: Some(SECOND.into()),
            ttl_hours: 1,
        });
        book.save().unwrap();
        drop(book);
        let mut next = form;
        next.scope.lab = "lab-b".into();
        let resolve = || async { Ok(crate::cloud::machines::Checkout::fixture(path.to_owned())) };
        for outcome in [
            "failed",
            "partial",
            "untagged",
            "lookup-failed",
            "still-exists",
        ] {
            fs::write(root.join("old"), outcome).unwrap();
            assert!(
                create(&state, &next, resolve, async |_| Ok(()))
                    .await
                    .is_err()
            );
            let book = Book::open(&state.directories.azure).unwrap();
            assert_eq!(book.rows.len(), 1);
            assert_eq!(book.rows[0].request.token, old.token);
            assert!(!root.join("posts").exists());
        }
        // A launch without a receipt can be delayed by the provider.
        // Even authoritative absence cannot release it during its billing window.
        fs::write(root.join("old"), "absent").unwrap();
        let mut book = Book::open(&state.directories.azure).unwrap();
        book.rows[0].identity = None;
        book.save().unwrap();
        drop(book);
        assert!(
            create(&state, &next, resolve, async |_| Ok(()))
                .await
                .is_err()
        );
        assert!(!root.join("posts").exists());
        let mut book = Book::open(&state.directories.azure).unwrap();
        assert_eq!(book.rows.len(), 1);
        book.rows[0].identity = Some(SECOND.into());
        book.save().unwrap();
        drop(book);
        let vm = create(&state, &next, resolve, async |question| {
            assert!(question.contains("/providers/Microsoft.DevTestLab/labs/lab-b"));
            assert!(question.contains(FIRST));
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(vm.scope, AzureScope::from(next.scope));
        assert_ne!(vm.launch_token, old.token);
        let posts = fs::read_to_string(root.join("posts")).unwrap();
        assert_eq!(posts.lines().count(), 1);
        assert!(posts.contains("/labs/lab-b/createEnvironment?"));
        assert!(!posts.contains("/labs/lab/createEnvironment?"));
        let book = Book::open(&state.directories.azure).unwrap();
        assert_eq!(book.rows.len(), 1);
        assert_eq!(book.rows[0].identity, Some(vm.identity));
    }
    #[tokio::test]
    async fn replacing_the_directory_or_git_identity_at_the_approved_path_never_dispatches() {
        for mode in ["directory", "git-directory", "gitfile", "gitfile-content"] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let state = fixture(root);
            let checkout = root.join("checkout");
            fs::create_dir(&checkout).unwrap();
            let git = checkout.join(".git");
            if mode == "git-directory" {
                fs::create_dir(&git).unwrap();
            }
            if mode.starts_with("gitfile") {
                fs::write(&git, "gitdir: ../original").unwrap();
            }
            let mut form = ask();
            form.scope.lab = "lab-b".into();
            let error = create(
                &state,
                &form,
                || async { Ok(crate::cloud::machines::Checkout::fixture(checkout.clone())) },
                async |question| {
                    assert!(question.contains(checkout.to_str().unwrap()));
                    match mode {
                        "directory" => {
                            fs::rename(&checkout, root.join("old-dir")).unwrap();
                            fs::create_dir(&checkout).unwrap();
                        }
                        "git-directory" => {
                            fs::rename(&git, root.join("old-git")).unwrap();
                            fs::create_dir(&git).unwrap();
                        }
                        "gitfile" => {
                            fs::rename(&git, root.join("old-git")).unwrap();
                            fs::write(&git, "gitdir: ../original").unwrap();
                        }
                        _ => fs::write(&git, "gitdir: ../replacement").unwrap(),
                    }
                    Ok(())
                },
            )
            .await
            .unwrap_err();
            assert!(
                error.message.contains("changed during confirmation"),
                "{mode}: {error:?}"
            );
            assert!(!root.join("posts").exists());
            assert!(!state.directories.azure.join("reservations.json").exists());
        }
    }
    #[tokio::test]
    async fn git_directory_replaced_by_the_inventory_receiver_never_reserves_or_dispatches() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let state = fixture(root);
        let folder = root.join("checkout");
        fs::create_dir_all(folder.join(".git")).unwrap();
        let mut form = ask();
        form.scope.lab = "lab-b".into();
        let result = create(
            &state,
            &form,
            || async { Ok(crate::cloud::machines::Checkout::fixture(&folder)) },
            async |_| {
                fs::write(root.join("replace-git-during-inventory"), "").unwrap();
                Ok(())
            },
        )
        .await;
        assert!(result.unwrap_err().message.contains("checkout changed"));
        assert!(root.join("approved-git").is_dir());
        assert!(!state.directories.azure.join("reservations.json").exists());
        assert!(!root.join("posts").exists());
    }

    #[tokio::test]
    async fn checkout_replacement_after_reservation_releases_it_without_an_arm_post() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let state = fixture(root);
        let folder = root.join("checkout");
        fs::create_dir(&folder).unwrap();
        let mut form = ask();
        form.scope.lab = "lab-b".into();
        let result = create(
            &state,
            &form,
            || async {
                if state.directories.azure.join("reservations.json").exists() {
                    fs::rename(&folder, root.join("original")).unwrap();
                    fs::create_dir(&folder).unwrap();
                }
                Ok(crate::cloud::machines::Checkout::fixture(&folder))
            },
            async |_| Ok(()),
        )
        .await;
        assert!(result.unwrap_err().message.contains("checkout changed"));
        assert!(root.join("original").is_dir());
        assert!(!root.join("posts").exists());
        assert!(
            Book::open(&state.directories.azure)
                .unwrap()
                .rows
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_lab_changed_during_approval_never_receives_creation() {
        let temp = tempfile::tempdir().unwrap();
        let state = fixture(temp.path());
        let mut form = ask();
        form.scope.lab = "lab-b".into();
        let err = create(
            &state,
            &form,
            || async {
                Ok(crate::cloud::machines::Checkout::fixture(
                    temp.path().to_owned(),
                ))
            },
            async |question| {
                assert!(question.contains(FIRST));
                fs::write(temp.path().join("identity"), SECOND).unwrap();
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("changed after approval"));
        assert!(!temp.path().join("posts").exists());
        assert!(
            Book::open(&state.directories.azure)
                .unwrap()
                .rows
                .is_empty()
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn declined_or_moved_checkout_never_reaches_azure() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("az");
    fs::write(&fixture,r#"#!/bin/sh
case "$1 $2" in "lab show") echo '{"id":"/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/rg/providers/Microsoft.DevTestLab/labs/lab","uniqueIdentifier":"11111111-2222-3333-4444-dddddddddddd","location":"eastus"}';; *) exit 3;; esac"#).unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    let state = Azure::new(
        dir.path(),
        Clis::in_dirs(vec![dir.path().into()], std::time::Duration::from_secs(3)),
    );
    let form = ask();
    let checkout = dir.path().join("checkout-a");
    fs::create_dir(&checkout).unwrap();
    let err = create(
        &state,
        &form,
        || async { Ok(crate::cloud::machines::Checkout::fixture(checkout.clone())) },
        async |question| {
            for value in [
                "/checkout-a",
                &form.scope.subscription,
                "Standard_B2s",
                "workers",
                "11111111-2222-3333-4444-dddddddddddd",
                "/providers/Microsoft.DevTestLab/labs/lab",
                "24 additional hours",
            ] {
                assert!(question.contains(value));
            }
            Err(CommandError::new(ErrorCode::Cancelled, "Cancelled"))
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err.code, ErrorCode::Cancelled));
    let calls = std::cell::Cell::new(0);
    let moved = create(
        &state,
        &form,
        || {
            let n = calls.get();
            calls.set(n + 1);
            let path = if n == 0 {
                checkout.clone()
            } else {
                dir.path().join("different")
            };
            async move { Ok(crate::cloud::machines::Checkout::fixture(path)) }
        },
        async |_| Ok(()),
    )
    .await
    .unwrap_err();
    assert!(moved.message.contains("changed during confirmation"));
    assert!(!state.directories.azure.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_fresh_refusal_releases_the_slot_but_an_ambiguous_dispatch_is_not_repeated() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("az");
    fs::write(&fixture,r#"#!/bin/sh
cd "$(dirname "$0")"
case "$1 $2" in
"lab show") echo '{"id":"/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/rg/providers/Microsoft.DevTestLab/labs/lab","uniqueIdentifier":"11111111-2222-3333-4444-dddddddddddd","location":"eastus"}' ;;
"lab vm") echo '[]' ;;
"rest --method") echo sent >> dispatches
  if [ -f deny ]; then python3 -c 'import json,sys;print("ERROR: Forbidden("+json.dumps({"error":{"message":"private-provider-detail"*400,"code":"AuthorizationFailed"}})+")",file=sys.stderr)'; else echo 'No response' >&2; fi
  exit 1 ;;
*) exit 3 ;;
esac"#).unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    let state = Azure::new(
        dir.path(),
        Clis::in_dirs(vec![dir.path().into()], std::time::Duration::from_secs(3)),
    );
    let form = ask();
    let folder = || async {
        Ok(crate::cloud::machines::Checkout::fixture(
            dir.path().to_owned(),
        ))
    };
    fs::write(dir.path().join("deny"), "").unwrap();
    let denied = create(&state, &form, folder, async |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(
        denied.message,
        "Azure denied this launch. Check lab permissions and policy."
    );
    assert!(
        Book::open(&state.directories.azure)
            .unwrap()
            .rows
            .is_empty()
    );
    fs::remove_file(dir.path().join("deny")).unwrap();
    assert!(
        create(&state, &form, folder, async |_| Ok(()))
            .await
            .is_err()
    );
    let token = Book::open(&state.directories.azure).unwrap().rows[0]
        .request
        .token
        .clone();
    assert!(
        create(&state, &form, folder, async |_| Ok(()))
            .await
            .unwrap_err()
            .message
            .contains("unresolved")
    );
    assert_eq!(
        Book::open(&state.directories.azure).unwrap().rows[0]
            .request
            .token,
        token
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("dispatches"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}
