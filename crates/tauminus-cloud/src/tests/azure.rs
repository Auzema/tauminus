// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::Dir;
use crate::azure::{AzureCreateError, AzureLaunch, AzureScope};
use serde_json::{Value, json};

const SUB: &str = "11111111-2222-3333-4444-555555555555";
const LAB_ID: &str = "11111111-2222-3333-4444-aaaaaaaaaaaa";
const VM_ID: &str = "11111111-2222-3333-4444-bbbbbbbbbbbb";
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9";

fn request() -> AzureLaunch {
    AzureLaunch {
        scope: AzureScope {
            subscription: SUB.into(),
            group: "rg".into(),
            lab: "lab".into(),
        },
        token: "0123456789abcdef0123456789abcdef".into(),
        checkout: "wt-checkout".into(),
        expiry: 2_000_000_000,
        image: "Canonical:ubuntu-24_04-lts:server:latest".into(),
        size: "Standard_B2s".into(),
        network: "labnet".into(),
        subnet: "workers".into(),
        login: "worker".into(),
        public_key: KEY.into(),
    }
}
fn fixture(dir: &Dir, r: &AzureLaunch) {
    let base =
        format!("/subscriptions/{SUB}/resourceGroups/rg/providers/Microsoft.DevTestLab/labs/lab");
    let cid = format!(
        "/subscriptions/{SUB}/resourceGroups/backing/providers/Microsoft.Compute/virtualMachines/backing"
    );
    let name = format!("tm-{}", r.token);
    let row = json!({"id":format!("{base}/virtualMachines/{name}"),"name":name,"uniqueIdentifier":LAB_ID,
   "computeId":cid,"expirationDate":"2033-05-18T03:33:20.000+00:00",
   "tags":{"tauminusManaged":"worktree-v1","tauminusLaunch":r.token,"tauminusCheckout":r.checkout,"tauminusExpires":"2000000000"}});
    for (file, value) in [
        (
            "lab",
            json!({"id":base,"uniqueIdentifier":"11111111-2222-3333-4444-dddddddddddd","location":"eastus"}),
        ),
        ("one", row.clone()),
        ("empty", json!([])),
        ("all", json!([row])),
        (
            "compute",
            json!({"id":cid,"vmId":VM_ID,"privateIps":"192.0.2.10","diagnosticsProfile":{"bootDiagnostics":{"enabled":true}}}),
        ),
    ] {
        std::fs::write(dir.0.join(file), value.to_string()).unwrap();
    }
    let text = format!(
        "boot\n-----BEGIN SSH HOST KEY KEYS-----\n{KEY} root@fixture\n-----END SSH HOST KEY KEYS-----\n"
    );
    std::fs::write(dir.0.join("console"), serde_json::to_string(&text).unwrap()).unwrap();
    dir.cli("az",r#"set -eu
cd "$(dirname "$0")"
case "$*" in *"--subscription 11111111-2222-3333-4444-555555555555"*) ;; *) exit 71 ;; esac
case "$1 $2" in
"lab show") cat lab ;;
"lab vm")
  case "$3" in list) case "$*" in *"--all"*) ;; *) exit 72;; esac; if [ -f created ]; then cat all; else cat empty; fi ;; show) cat one ;; *) exit 73 ;; esac ;;
"rest --method")
  [ "$3" = post ] && [ "$4" = --url ] && [ "$5" = "https://management.azure.com/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/rg/providers/Microsoft.DevTestLab/labs/lab/createEnvironment?api-version=2018-09-15" ] && [ "$6" = --body ] || exit 74
  printf '%s' "$7" > received
  if [ -f denied ]; then echo 'ERROR: Forbidden({"error":{"code":"AuthorizationFailed"}})' >&2; exit 1; fi
  : > created ;;
"vm show") cat compute ;;
"vm boot-diagnostics") cat console; if [ -f replace ]; then mv replacement compute; fi ;;
*) exit 75 ;;
esac"#);
}

#[tokio::test]
async fn azure_create_and_console_verify_the_resource_receiving_the_request() {
    let d = Dir::new("azure-lab-success");
    let r = request();
    fixture(&d, &r);
    let c = d.clis();
    let vm = c
        .azure_create(&r, &c.azure_lab(&r.scope).await.unwrap())
        .await
        .unwrap();
    let body: Value =
        serde_json::from_slice(&std::fs::read(d.0.join("received")).unwrap()).unwrap();
    assert_eq!(body["name"], format!("tm-{}", r.token));
    assert_eq!(body["properties"]["expirationDate"], "2033-05-18T03:33:20Z");
    assert_eq!(body["properties"]["sshKey"], KEY);
    assert_eq!(body["properties"]["userName"], "worker");
    assert_eq!(body["properties"]["labSubnetName"], "workers");
    assert_eq!(
        body["properties"]["galleryImageReference"]["publisher"],
        "Canonical"
    );
    assert_eq!(body["tags"]["tauminusCheckout"], r.checkout);
    assert!(
        body["identity"].is_null()
            && body["properties"]["password"].is_null()
            && body["properties"]["customData"].is_null()
    );
    let listed = c.azure_machines(&r.scope).await.unwrap();
    assert!(!listed.incomplete);
    assert_eq!(listed.machines, vec![vm.clone()]);
    let portal = c.azure_cleanup_page(&vm).await.unwrap();
    assert!(portal.ends_with(&format!("/virtualMachines/{}/overview", vm.name)));
    let mut stale = vm.clone();
    stale.identity = "11111111-2222-3333-4444-cccccccccccc".into();
    assert!(c.azure_cleanup_page(&stale).await.is_err());
    let (generation, address, key) = c.azure_console(&vm).await.unwrap();
    assert_eq!(generation, VM_ID);
    assert_eq!(address.to_string(), "192.0.2.10");
    assert_eq!(key, KEY);
    let first =
        format!("-----BEGIN SSH HOST KEY KEYS-----\n{KEY}\n-----END SSH HOST KEY KEYS-----\n");
    for (suffix, usable) in [
        (first.as_str(), true),
        (
            "-----BEGIN SSH HOST KEY KEYS-----\nssh-rsa fixture\n-----END SSH HOST KEY KEYS-----\n",
            false,
        ),
        ("-----BEGIN SSH HOST KEY KEYS-----\n", false),
    ] {
        std::fs::write(
            d.0.join("console"),
            serde_json::to_string(&format!("{first}{suffix}")).unwrap(),
        )
        .unwrap();
        let result = c.azure_console(&vm).await;
        if usable {
            assert_eq!(result.unwrap().2, KEY);
        } else {
            assert!(result.is_err());
        }
    }
    std::fs::write(d.0.join("console"), serde_json::to_string(&first).unwrap()).unwrap();
    let mut replacement: Value =
        serde_json::from_slice(&std::fs::read(d.0.join("compute")).unwrap()).unwrap();
    replacement["vmId"] = json!("11111111-2222-3333-4444-cccccccccccc");
    std::fs::write(d.0.join("replacement"), replacement.to_string()).unwrap();
    std::fs::write(d.0.join("replace"), "").unwrap();
    assert!(c.azure_console(&vm).await.unwrap_err().contains("changed"));
}
#[tokio::test]
async fn azure_refusals_and_a_damaged_sibling_preserve_healthy_identity() {
    let d = Dir::new("azure-lab-refused");
    let r = request();
    fixture(&d, &r);
    let c = d.clis();
    std::fs::write(d.0.join("denied"), "").unwrap();
    assert!(matches!(
        c.azure_create(&r, &c.azure_lab(&r.scope).await.unwrap())
            .await
            .unwrap_err(),
        AzureCreateError::Rejected(_)
    ));
    assert!(!d.0.join("created").exists());
    std::fs::remove_file(d.0.join("denied")).unwrap();
    let m = c
        .azure_create(&r, &c.azure_lab(&r.scope).await.unwrap())
        .await
        .unwrap();
    let good: Value = serde_json::from_slice(&std::fs::read(d.0.join("one")).unwrap()).unwrap();
    let mut bad = good.clone();
    bad["name"] = json!("tm-ffffffffffffffffffffffffffffffff");
    bad["id"] = json!(format!(
        "/subscriptions/{SUB}/resourceGroups/rg/providers/Microsoft.DevTestLab/labs/lab/virtualMachines/tm-ffffffffffffffffffffffffffffffff"
    ));
    bad["tags"]["tauminusExpires"] = json!("wrong");
    std::fs::write(d.0.join("all"), json!([good, bad]).to_string()).unwrap();
    let listed = c.azure_machines(&r.scope).await.unwrap();
    assert!(listed.incomplete);
    assert_eq!(listed.machines, vec![m.clone()]);
    std::fs::write(d.0.join("console"), "ssh-ed25519 untrusted\n").unwrap();
    assert!(c.azure_console(&m).await.is_err());
}

#[tokio::test]
async fn incomplete_or_oversized_authorization_errors_never_release_an_unknown_launch() {
    let d = Dir::new("azure-denial-boundary");
    let r = request();
    fixture(&d, &r);
    let cli = std::fs::read_to_string(d.0.join("az")).unwrap();
    let cli = cli.replace(
        "  : > created ;;",
        "  if [ -f response ]; then cat response >&2; exit 1; fi\n  : > created ;;",
    );
    assert!(cli.contains("cat response"));
    std::fs::write(d.0.join("az"), cli).unwrap();
    let c = d.clis();
    let lab = c.azure_lab(&r.scope).await.unwrap();
    let natural = |n: usize| {
        format!(
            "ERROR: Forbidden({{\"error\":{{\"message\":\"{}\",\"code\":\"AuthorizationFailed\"}}}})",
            "private".repeat(n)
        )
    };
    for reply in [
        natural(10_000),
        format!("{} trailing", natural(80)),
        "ERROR: Forbidden(".to_owned(),
    ] {
        std::fs::write(d.0.join("response"), reply).unwrap();
        let err = c.azure_create(&r, &lab).await.unwrap_err();
        assert!(matches!(err, AzureCreateError::Unconfirmed(_)));
        assert!(!err.to_string().contains("private"));
    }
}
