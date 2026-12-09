// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::Dir;
use crate::gce::{GceLaunch, GceScope};
use crate::machines::{CreateError, LaunchState};
use serde_json::{Value, json};

const TOKEN: &str = "1234567890abcdef1234567890abcdef";
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9";

fn launch() -> GceLaunch {
    GceLaunch {
        scope: GceScope {
            project: "example-project".into(),
            zone: "us-central1-a".into(),
        },
        machine_type: "e2-micro".into(),
        subnet: "default".into(),
        worktree: "checkout-one".into(),
        client_token: TOKEN.into(),
        expires_at: 2_100_000_000,
    }
}

fn row(request: &GceLaunch) -> Value {
    let zone = format!(
        "https://www.googleapis.com/compute/v1/projects/{}/zones/{}",
        request.scope.project, request.scope.zone
    );
    let name = format!("tauminus-{}", request.client_token);
    json!({"zone":zone, "name":name, "id":"904281", "selfLink":format!("{zone}/instances/{name}"),
        "labels":{"tauminus-owner":"worktree-v1", "tauminus-worktree":request.worktree, "tauminus-launch":request.client_token,
            "tauminus-expiry":request.expires_at.to_string()}, "networkInterfaces":[{"networkIP":"10.0.0.2","accessConfigs":[{"natIP":"192.0.2.5"}]}]})
}

fn put(dir: &Dir, filename: &str, value: &Value) {
    std::fs::write(dir.0.join(filename), serde_json::to_vec(value).unwrap()).unwrap();
}

fn fixture(dir: &Dir, r: &GceLaunch) {
    let instance = row(r);
    put(dir, "instance", &instance);
    put(dir, "listed", &json!([instance]));
    put(dir, "created", &json!([instance]));
    std::fs::write(
        dir.0.join("serial"),
        format!("boot\r\nTAUMINUS_GCE_HOST_KEY_V1 904281 {TOKEN} {KEY}\r\n"),
    )
    .unwrap();
    dir.cli(
        "gcloud",
        r#"set -eu
cd "$(dirname "$0")"
if [ "$1" = projects ]; then
  [ ! -f refuse-project ] || exit 4
  [ "$2" = describe ] && [ "$3" = example-project ] || exit 3
  echo '{"projectId":"example-project","projectNumber":"987654321"}'
  exit 0
fi
[ "$1" = compute ] && [ "$2" = instances ] || exit 3
action=$3
case "$action" in
  create)
    while [ "$#" -gt 0 ]; do
      if [ "$1" = "--metadata-from-file" ]; then cp "${2#startup-script=}" guest; fi
      shift
    done
    cat created ;;
  describe) cat instance ;;
  list) cat listed ;;
  get-serial-port-output) cat serial ;;
  delete) printf '[]' > listed ;;
  *) exit 3 ;;
esac"#,
    );
}

#[tokio::test]
async fn google_launch_inventory_serial_pin_and_cleanup_use_the_approved_project_and_zone() {
    let dir = Dir::new("google-lifecycle");
    let request = launch();
    fixture(&dir, &request);
    let clis = dir.clis();
    let found = clis.gce_create(&request).await.unwrap();
    assert_eq!(found.address.as_deref(), Some("192.0.2.5"));
    let listed = clis.gce_machines(&request.scope).await.unwrap();
    assert!(!listed.incomplete);
    assert_eq!(listed.machines.as_slice(), std::slice::from_ref(&found));
    assert_eq!(clis.gce_host_key(&found).await.unwrap(), KEY);
    clis.gce_terminate(&found).await.unwrap();
    assert_eq!(
        clis.gce_launch_state(&request.scope, TOKEN).await.unwrap(),
        LaunchState::Absent
    );
    let log = dir.log("gcloud");
    for line in log.lines() {
        assert!(line.contains("--project|example-project|--quiet|"));
        if !line.contains("instances|list|") {
            assert!(line.contains("--zone|us-central1-a|"));
        }
    }
    let first = log.lines().next().unwrap();
    for arg in [
        "--image-project|debian-cloud|--image-family|debian-12|",
        "--no-service-account|--no-scopes|",
        "--boot-disk-auto-delete|",
        "--termination-time|2036-07-18T13:20:00Z|",
        "--instance-termination-action|DELETE|",
        "--metadata|enable-oslogin=TRUE|",
        "tauminus-expiry=2100000000",
        "--machine-type|e2-micro|--subnet|projects/example-project/regions/us-central1/subnetworks/default|",
    ] {
        assert!(first.contains(arg), "missing {arg}");
    }
    let guest = std::fs::read_to_string(dir.0.join("guest")).unwrap();
    assert!(
        guest.contains(TOKEN) && guest.contains("/instance/id") && guest.contains("/dev/ttyS0")
    );
    assert!(
        !guest.contains("credentials")
            && !guest.contains("service-accounts")
            && !guest.contains("access-token")
    );
    assert!(log.contains("get-serial-port-output|") && log.contains("--port|1|--start|0|"));
}

#[tokio::test]
async fn changed_google_receipts_and_damaged_inventory_fail_closed() {
    let dir = Dir::new("google-receipts");
    let mut request = launch();
    fixture(&dir, &request);
    let clis = dir.clis();
    request.subnet = "--project=elsewhere".into();
    assert!(matches!(
        clis.gce_create(&request).await,
        Err(CreateError::Rejected(_))
    ));
    assert_eq!(dir.log("gcloud"), "");
    request.subnet = "default".into();
    let expected = clis.gce_create(&request).await.unwrap();
    let mut damaged = row(&request);
    damaged["labels"]["tauminus-worktree"] = Value::Null;
    damaged["id"] = json!("904282");
    put(&dir, "listed", &json!([row(&request), damaged]));
    let partial = clis.gce_machines(&request.scope).await.unwrap();
    assert!(partial.incomplete);
    assert_eq!(partial.machines.as_slice(), std::slice::from_ref(&expected));
    put(&dir, "listed", &json!([row(&request), row(&request)]));
    let duplicate = clis.gce_machines(&request.scope).await.unwrap();
    assert!(duplicate.incomplete && duplicate.machines.is_empty());
    let mut replacement = row(&request);
    replacement["id"] = json!("904283");
    put(&dir, "instance", &replacement);
    assert!(clis.gce_terminate(&expected).await.is_err());
    assert!(clis.gce_host_key(&expected).await.is_err());
    let log = dir.log("gcloud");
    assert!(
        !log.contains("instances|delete|") && !log.contains("instances|get-serial-port-output|")
    );
    put(&dir, "instance", &row(&request));
    for output in [
        String::new(),
        format!("TAUMINUS_GCE_HOST_KEY_V1 904283 {TOKEN} {KEY}"),
        format!("TAUMINUS_GCE_HOST_KEY_V1 904281 {TOKEN} ssh-ed25519 bad"),
    ] {
        std::fs::write(dir.0.join("serial"), output).unwrap();
        assert!(clis.gce_host_key(&expected).await.is_err());
    }
    replacement["selfLink"] =
        json!("https://www.googleapis.com/compute/v1/projects/other/zones/other/instances/other");
    put(&dir, "created", &json!([replacement]));
    assert!(matches!(
        clis.gce_create(&request).await,
        Err(CreateError::Uncertain(_))
    ));
}

#[tokio::test]
async fn numeric_google_links_require_the_requested_project_number_and_exact_zone() {
    let dir = Dir::new("google-project-number");
    let request = launch();
    fixture(&dir, &request);
    let clis = dir.clis();
    let expected = clis.gce_create(&request).await.unwrap();
    let replace_links = |zone: &str, project: &str| {
        let mut actual = row(&request);
        for name in ["zone", "selfLink"] {
            let uri = actual[name]
                .as_str()
                .unwrap()
                .replace("example-project", project)
                .replace("us-central1-a", zone);
            actual[name] = json!(uri);
        }
        actual
    };
    put(
        &dir,
        "instance",
        &replace_links("us-central1-a", "987654321"),
    );
    assert_eq!(clis.gce_machine(&expected).await.unwrap(), expected);
    put(
        &dir,
        "instance",
        &replace_links("us-central1-a", "111111111"),
    );
    assert!(clis.gce_terminate(&expected).await.is_err());
    put(
        &dir,
        "instance",
        &replace_links("us-central1-b", "987654321"),
    );
    assert!(clis.gce_terminate(&expected).await.is_err());
    std::fs::write(dir.0.join("refuse-project"), b"").unwrap();
    put(
        &dir,
        "listed",
        &json!([row(&request), replace_links("us-central1-b", "987654321")]),
    );
    let partial = clis.gce_machines(&request.scope).await.unwrap();
    assert!(partial.incomplete);
    assert_eq!(partial.machines, [expected]);
    assert!(
        dir.log("gcloud")
            .contains("projects|describe|example-project|")
    );
    assert!(!dir.log("gcloud").contains("instances|delete|"));
}
