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
    let end = time::OffsetDateTime::from_unix_timestamp(i64::try_from(request.expires_at).unwrap())
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let project = format!(
        "https://www.googleapis.com/compute/v1/projects/{}",
        request.scope.project
    );
    json!({"zone":zone, "name":name, "id":"904281", "selfLink":format!("{zone}/instances/{name}"),
        "machineType":format!("{zone}/machineTypes/{}", request.machine_type),
        "scheduling":{"terminationTime":end,"instanceTerminationAction":"DELETE"},
        "disks":[{"boot":true,"autoDelete":true,"source":format!("{zone}/disks/boot-volume")}], "serviceAccounts":[],
        "metadata":{"items":[{"key":"enable-oslogin","value":"TRUE"}]},
        "labels":{"tauminus-owner":"worktree-v1", "tauminus-worktree":request.worktree, "tauminus-launch":request.client_token,
            "tauminus-expiry":request.expires_at.to_string()},
        "networkInterfaces":[{"subnetwork":format!("{project}/regions/us-central1/subnetworks/{}",request.subnet),
            "networkIP":"10.0.0.2","accessConfigs":[{"natIP":"192.0.2.5"}]}]})
}

fn put(dir: &Dir, filename: &str, value: &Value) {
    std::fs::write(dir.0.join(filename), serde_json::to_vec(value).unwrap()).unwrap();
}

fn insert(request: &GceLaunch) -> Value {
    let instance = row(request);
    let zone = instance["zone"].as_str().unwrap();
    json!({"id":"517", "name":"operation-fixture", "zone":zone,
        "selfLink":format!("{zone}/operations/operation-fixture"), "operationType":"insert",
        "targetLink":instance["selfLink"], "targetId":instance["id"], "status":"DONE"})
}

fn fixture(dir: &Dir, r: &GceLaunch) {
    let instance = row(r);
    let source = "https://www.googleapis.com/compute/v1/projects/debian-cloud/global/images/debian-12-fixture";
    put(
        dir,
        "disks",
        &json!([{"selfLink":instance["disks"][0]["source"], "sourceImage":source, "sourceImageId":"302"}]),
    );
    put(
        dir,
        "images",
        &json!([{"selfLink":source, "family":"debian-12","id":"302"}]),
    );
    put(dir, "instance", &instance);
    put(dir, "listed", &json!([instance]));
    put(dir, "created", &json!([insert(r)]));
    put(dir, "operation", &insert(r));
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
[ "$1" = compute ] || exit 3
case "$2:$3" in
  disks:list) cat disks; exit 0 ;;
  images:list) cat images; exit 0 ;;
  operations:describe)
    [ "$4" = operation-fixture ] || exit 3
    if [ -f refuse-operation ]; then cat refuse-operation >&2; exit 1; fi
    cat operation; exit 0 ;;
esac
[ "$2" = instances ] || exit 3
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
  get-serial-port-output) cat serial; [ ! -f after-serial ] || cp after-serial instance ;;
  *) exit 3 ;;
esac"#,
    );
}

#[tokio::test]
async fn google_launch_inventory_and_serial_pin_use_the_approved_terms_and_final_address() {
    let dir = Dir::new("google-lifecycle");
    let request = launch();
    fixture(&dir, &request);
    let clis = dir.clis();
    let mut ack = row(&request);
    ack.as_object_mut().unwrap().remove("serviceAccounts");
    put(&dir, "instance", &ack);
    let found = clis.gce_create(&request).await.unwrap();
    assert_eq!(found.address.as_deref(), Some("192.0.2.5"));
    let listed = clis.gce_machines(&request.scope).await.unwrap();
    assert!(!listed.incomplete);
    assert_eq!(listed.machines.as_slice(), std::slice::from_ref(&found));
    let mut changed = row(&request);
    changed["networkInterfaces"][0]["accessConfigs"][0]["natIP"] = json!("192.0.2.9");
    put(&dir, "after-serial", &changed);
    let (current, key) = clis.gce_host_key(&found).await.unwrap();
    assert_eq!(key, KEY);
    assert_eq!(current.address.as_deref(), Some("192.0.2.9"));
    changed["id"] = json!("904282");
    put(&dir, "after-serial", &changed);
    assert!(clis.gce_host_key(&found).await.is_err());
    assert_eq!(
        clis.gce_launch_state(&request.scope, TOKEN).await.unwrap(),
        LaunchState::Active
    );
    let log = dir.log("gcloud");
    for line in log.lines() {
        if line.contains("images|list|") {
            assert!(
                line.contains("--project|debian-cloud|")
                    && line.contains("name=(debian-12-fixture)")
            );
        } else {
            assert!(line.contains("--project|example-project|"));
        }
        if line.contains("instances|") && !line.contains("instances|list|") {
            assert!(line.contains("--zone|us-central1-a|"));
        }
    }
    let first = log.lines().next().unwrap();
    assert!(!log.contains("instances|delete|"));
    for arg in [
        "--image-project|debian-cloud|--image-family|debian-12|",
        "--async|--format=json(id,name,selfLink,zone,operationType,targetLink,targetId,status,error,httpErrorStatusCode)",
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
    let mut unscheduled = row(&request);
    unscheduled["scheduling"]["terminationTime"] = Value::Null;
    put(&dir, "instance", &unscheduled);
    assert!(matches!(
        clis.gce_create(&request).await,
        Err(CreateError::Uncertain(_))
    ));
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
    assert!(clis.gce_machine(&expected).await.is_err());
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
    put(&dir, "instance", &replacement);
    assert!(matches!(
        clis.gce_create(&request).await,
        Err(CreateError::Uncertain(_))
    ));
}

#[tokio::test]
async fn google_create_keeps_the_insert_target_when_the_instance_name_is_reused() {
    let dir = Dir::new("google-insert-target");
    let request = launch();
    fixture(&dir, &request);
    let mut pending = insert(&request);
    pending["status"] = json!("RUNNING");
    pending.as_object_mut().unwrap().remove("targetId");
    put(&dir, "created", &json!([pending]));
    let mut replacement = row(&request);
    replacement["id"] = json!("904282");
    put(&dir, "instance", &replacement);
    put(&dir, "listed", &json!([replacement]));
    let mut original = None;
    let clis = dir.clis();
    let result = clis
        .gce_create_recording_target(&request, |id| {
            original = Some(id.to_owned());
            Ok(())
        })
        .await;
    assert!(matches!(result, Err(CreateError::Uncertain(_))));
    assert_eq!(original.as_deref(), Some("904281"));
    assert_eq!(
        clis.gce_machines(&request.scope).await.unwrap().machines[0].instance_id,
        "904282"
    );
    let log = dir.log("gcloud");
    assert!(log.contains(
        "operations|describe|operation-fixture|--zone|us-central1-a|--project|example-project|"
    ));
    assert!(log.contains("instances|describe|") && !log.contains("instances|delete|"));
    assert_eq!(log.matches("instances|create|").count(), 1);
}

#[tokio::test]
async fn google_create_requires_a_scoped_insert_to_record_an_original_id() {
    let dir = Dir::new("google-insert-proof");
    let request = launch();
    fixture(&dir, &request);
    let op = insert(&request);
    for (field, value) in [
        ("targetId", Value::Null),
        ("targetId", json!("0")),
        ("operationType", json!("delete")),
        ("id", json!("not-an-id")),
        (
            "targetLink",
            json!(
                op["targetLink"]
                    .as_str()
                    .unwrap()
                    .replace("example-project", "another-project")
            ),
        ),
        (
            "selfLink",
            json!(
                op["selfLink"]
                    .as_str()
                    .unwrap()
                    .replace("us-central1-a", "us-central1-b")
            ),
        ),
    ] {
        let mut invalid = op.clone();
        invalid[field] = value;
        put(&dir, "created", &json!([invalid]));
        let result = dir
            .clis()
            .gce_create_recording_target(&request, |_| panic!("unproven {field}"))
            .await;
        assert!(matches!(result, Err(CreateError::Uncertain(_))), "{field}");
    }
    assert!(!dir.log("gcloud").contains("instances|describe|"));
}

#[tokio::test]
async fn google_insert_quota_refusal_and_failed_operation_read_have_distinct_outcomes() {
    let dir = Dir::new("google-operation-errors");
    let request = launch();
    fixture(&dir, &request);
    let mut op = insert(&request);
    op["status"] = json!("PENDING");
    op.as_object_mut().unwrap().remove("targetId");
    put(&dir, "created", &json!([op]));
    let mut refused = op.clone();
    refused["status"] = json!("DONE");
    let clis = dir.clis();
    for code in [
        "QUOTA_EXCEEDED",
        "POOL_CAPACITY_INSUFFICIENT",
        "ZONE_RESOURCE_POOL_EXHAUSTED",
        "ZONE_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS",
        "REGION_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS",
    ] {
        refused["error"] = json!({"errors":[{"code":code}]});
        put(&dir, "operation", &refused);
        assert!(
            matches!(
                clis.gce_create_recording_target(&request, |_| panic!("failed insert"))
                    .await,
                Err(CreateError::Rejected(_))
            ),
            "{code}"
        );
    }
    refused["error"] =
        json!({"errors":[{"code":"ZONE_RESOURCE_POOL_EXHAUSTED"},{"code":"INTERNAL_ERROR"}]});
    put(&dir, "operation", &refused);
    assert!(matches!(
        clis.gce_create(&request).await,
        Err(CreateError::Uncertain(_))
    ));
    refused["error"] = json!({"errors":[{"code":"ZONE_RESOURCE_POOL_EXHAUSTED"}]});
    op["targetId"] = json!("904281");
    put(&dir, "created", &json!([op]));
    refused["targetId"] = json!("904282");
    put(&dir, "operation", &refused);
    assert!(matches!(
        clis.gce_create(&request).await,
        Err(CreateError::Uncertain(_))
    ));
    std::fs::write(dir.0.join("refuse-operation"), "Quota 'N2_CPUS' exceeded.").unwrap();
    let mut original = None;
    let result = clis
        .gce_create_recording_target(&request, |id| {
            original = Some(id.to_owned());
            Ok(())
        })
        .await;
    assert!(matches!(result, Err(CreateError::Uncertain(_))));
    assert_eq!(original.as_deref(), Some("904281"));
    assert!(!dir.log("gcloud").contains("instances|describe|"));
}

#[tokio::test]
async fn boot_disk_must_trace_to_the_approved_image_family_and_immutable_image_id() {
    let dir = Dir::new("google-boot-image");
    let request = launch();
    fixture(&dir, &request);
    let clis = dir.clis();
    let expected = clis.gce_create(&request).await.unwrap();
    let vm = row(&request);
    let disk = &vm["disks"][0]["source"];
    let source = "https://www.googleapis.com/compute/v1/projects/debian-cloud/global/images/debian-12-fixture";
    for (link, id, family) in [
        (source.to_owned(), "999", "debian-12"),
        (source.to_owned(), "302", "debian-11"),
        (
            source.replace("debian-cloud", "example-project"),
            "302",
            "debian-12",
        ),
    ] {
        put(
            &dir,
            "disks",
            &json!([{"selfLink":disk,"sourceImage":link,"sourceImageId":id}]),
        );
        put(
            &dir,
            "images",
            &json!([{"selfLink":source,"id":"302","family":family}]),
        );
        let listed = clis.gce_machines(&request.scope).await.unwrap();
        assert_eq!(listed.machines.len(), 1);
        assert_eq!(listed.machines[0].instance_id, expected.instance_id);
        assert!(listed.machines[0].gce_settings.is_none());
        assert!(clis.gce_machine(&expected).await.is_err());
    }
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
        for path in [
            "/zone",
            "/selfLink",
            "/machineType",
            "/networkInterfaces/0/subnetwork",
        ] {
            let resource = actual.pointer_mut(path).unwrap();
            let uri = resource
                .as_str()
                .unwrap()
                .replace("example-project", project)
                .replace("us-central1-a", zone);
            *resource = json!(uri);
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
    assert!(clis.gce_machine(&expected).await.is_err());
    put(
        &dir,
        "instance",
        &replace_links("us-central1-b", "987654321"),
    );
    assert!(clis.gce_machine(&expected).await.is_err());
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

fn google_create_refusal_fixture(label: &str) -> (Dir, GceLaunch) {
    let dir = Dir::new(label);
    let request = GceLaunch {
        machine_type: "n2-standard-2".into(),
        ..launch()
    };
    dir.cli(
        "gcloud",
        r#"cd "$(dirname "$0")"
cat refusal >&2
[ ! -f partial ] || cat partial
exit 1"#,
    );
    (dir, request)
}

#[tokio::test]
async fn only_an_insert_specific_rejection_releases_a_new_google_launch() {
    let (dir, request) = google_create_refusal_fixture("google-create-rejections");
    for (detail, definitive) in [
        (
            "Could not fetch resource:\n - Required 'compute.instances.create' permission for the requested project",
            true,
        ),
        (
            "HTTPError 403: Permission 'compute.instances.create' denied on resource 'project'",
            true,
        ),
        (
            "Could not fetch resource:\n - Required 'compute.subnetworks.use' permission for 'projects/example-project/regions/us-central1/subnetworks/default'",
            true,
        ),
        (
            "PERMISSION_DENIED: Permission 'compute.instances.setMetadata' denied on resource 'project'",
            true,
        ),
        (
            "Could not fetch resource:\n - Required 'compute.instances.get' permission for the requested instance",
            false,
        ),
        (
            "Could not fetch resource:\n - Quota 'CPUS' exceeded. Limit: 4",
            true,
        ),
        (
            "Could not fetch resource:\n - Quota 'N2_CPUS' exceeded. Limit: 4 in region us-central1.",
            true,
        ),
        (
            "Could not fetch resource:\n - Quota 'CPUS_PER_VM_FAMILY' exceeded. Limit: 4",
            true,
        ),
        (
            "Could not fetch resource:\n - Required 'compute.zoneOperations.get' permission for the operation",
            false,
        ),
        (
            "Could not fetch resource:\n - Quota 'READ_REQUESTS' exceeded. Limit: 60",
            false,
        ),
        (
            "Could not fetch resource:\n - The resource already exists",
            false,
        ),
        (
            "The zone 'projects/example-project/zones/us-central1-a' does not have enough resources available to fulfill the request. Try a different zone, or try again later.",
            true,
        ),
        (
            "Could not fetch resource:\n - The zone 'us-central1-a' does not have enough resources available to fulfill the request.",
            true,
        ),
        (
            "---\ncode: ZONE_RESOURCE_POOL_EXHAUSTED\nmessage: The zone 'projects/example-project/zones/us-central1-a' does not have enough resources\n  available to fulfill the request. Try a different zone, or try again later.",
            true,
        ),
        (
            "The zone 'us-central1-b' does not have enough resources available to fulfill the request.",
            false,
        ),
        (
            "The zone 'us-central1-a' does not have enough resources available to fulfill the request., Operation status unknown",
            false,
        ),
        (
            "---\ncode: ZONE_RESOURCE_POOL_EXHAUSTED\nmessage: The zone 'us-central1-a' does not have enough resources available to fulfill the request.\n---\ncode: INTERNAL_ERROR",
            false,
        ),
        ("Connection reset while awaiting the operation", false),
        (
            "Could not fetch resource:\n - Required 'compute.instances.create' permission for one instance\n - Uncertain status for another",
            false,
        ),
    ] {
        std::fs::write(
            dir.0.join("refusal"),
            format!("ERROR: (gcloud.compute.instances.create) {detail}\n"),
        )
        .unwrap();
        let error = dir.clis().gce_create(&request).await.unwrap_err();
        assert_eq!(
            matches!(error, CreateError::Rejected(_)),
            definitive,
            "{detail}"
        );
    }
}

async fn initial_capacity_error(dir: &Dir, request: &GceLaunch, detail: &str) -> CreateError {
    std::fs::write(
        dir.0.join("refusal"),
        format!("ERROR: (gcloud.compute.instances.create) {detail}\n"),
    )
    .unwrap();
    dir.clis().gce_create(request).await.unwrap_err()
}

const POOL_MESSAGE: &str = "The system can't create 1 instance(s) because there is not enough resource(s) in the selected us-central1-a zone. Request fewer resources, select a different machine type or zone, or use a reservation to secure the required capacity.";
const DETAILED_MESSAGE: &str = "The zone 'projects/example-project/zones/us-central1-a' does not have enough resources available to fulfill the request. 'resource type:compute'";
const VM_UNAVAILABLE: &str = "A n2-standard-2 VM instance with 2 local SSD(s) is currently unavailable in the us-central1-a zone, because of cpu_availability,local_ssd_availability root cause(s). Consider trying your request in the us-central1-b, us-central1-c zone(s), which currently has capacity to accommodate your request.";
const SDK_YAML: &str = "\
---
code: ZONE_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS
errorDetails:
- localizedMessage:
    locale: fr-FR
    message: Essayez une autre zone.
- errorInfo:
    domain: compute.googleapis.com
    metadata:
      zone: us-central1-a
      vmType: n2-standard-2
      zonesAvailable: us-central1-b,us-central1-c
    reason: cpu_availability,local_ssd_availability
message: A n2-standard-2 VM instance with 2 local SSD(s) is currently unavailable in the us-central1-a
  zone, because of cpu_availability,local_ssd_availability root cause(s). Consider trying your request
  in the us-central1-b, us-central1-c zone(s), which currently has capacity to accommodate your request.";

#[tokio::test]
async fn initial_capacity_pool_refusals_release_the_single_zonal_create() {
    let (dir, request) = google_create_refusal_fixture("initial-google-pool");
    for detail in [
        POOL_MESSAGE.to_owned(),
        format!("Could not fetch resource:\n - {POOL_MESSAGE}"),
        POOL_MESSAGE
            .replace(
                "instance(s) because there is not enough resource(s)",
                "instance because there are not enough resources",
            )
            .replace("selected us-central1-a", "selected 'us-central1-a'"),
        format!("\n - {POOL_MESSAGE}"),
        format!("message: {POOL_MESSAGE}\ncode: POOL_CAPACITY_INSUFFICIENT"),
    ] {
        assert!(
            matches!(
                initial_capacity_error(&dir, &request, &detail).await,
                CreateError::Rejected(_)
            ),
            "{detail}"
        );
    }
}

#[tokio::test]
async fn initial_capacity_detailed_zone_refusals_release_the_single_zonal_create() {
    let (dir, request) = google_create_refusal_fixture("initial-google-zone");
    for detail in [
        "A n2-standard-2 VM instance is currently unavailable in the us-central1-a zone.\n\nCapacity changes frequently, so try your request in a different zone, with a different VM hardware configuration, or at a later time. For more options, see troubleshooting documentation.".into(),
        DETAILED_MESSAGE.to_owned(),
        format!("Could not fetch resource:\n - {VM_UNAVAILABLE}"),
        SDK_YAML.to_owned(),
        SDK_YAML.replace("- errorInfo:", "  errorInfo:"),
        SDK_YAML.replace("metadata:", "metadatas:"),
        format!(
            "---\ncode: ZONE_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS\nmessage: >-\n  {DETAILED_MESSAGE}"
        ),
        format!("{VM_UNAVAILABLE} If you cannot move your VM to us-central1-b, us-central1-c, review the instructions to resolve the cpu_availability failure that are available in troubleshooting documentation, then try your request again. If your workload can't accommodate the suggested resolution, try your request with a different VM hardware configuration or at a later time."),
    ] {
        assert!(
            matches!(initial_capacity_error(&dir, &request, &detail).await, CreateError::Rejected(_)),
            "{detail}"
        );
    }
}

#[tokio::test]
async fn ambiguous_initial_capacity_responses_remain_uncertain() {
    let (dir, request) = google_create_refusal_fixture("uncertain-google-capacity");
    for detail in [
        POOL_MESSAGE.replace("create 1", "create 2"),
        POOL_MESSAGE.replace("us-central1-a", "us-central1-b"),
        format!("{POOL_MESSAGE}, operation status unknown"),
        format!("Could not fetch resource:\n - {POOL_MESSAGE}\n - transport error"),
        DETAILED_MESSAGE.replace("example-project", "foreign-project"),
        format!("{DETAILED_MESSAGE}, another insert could not be confirmed"),
        VM_UNAVAILABLE.replace("n2-standard-2", "a2-highgpu-1g"),
        SDK_YAML.replace("zone: us-central1-a", "zone: us-central1-b"),
        SDK_YAML.replace("vmType: n2-standard-2", "vmType: a2-highgpu-1g"),
        SDK_YAML.replace("vmType: n2-standard-2", "projectId: other-project"),
        SDK_YAML.replace("locale: fr-FR", "unexpected: fr-FR"),
        SDK_YAML.replace("localizedMessage:", "anotherError:"),
        SDK_YAML.replace("- errorInfo:", "- localizedMessage: null\n  errorInfo:"),
        SDK_YAML.replace("message: Essayez une autre zone.", "message: ''"),
        SDK_YAML.replace(
            "reason: cpu_availability,local_ssd_availability",
            "reason: internal_error",
        ),
        SDK_YAML.replace("in the us-central1-a", "in the us-central1-b"),
        SDK_YAML.replace(
            "ZONE_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS",
            "INTERNAL_ERROR",
        ),
        SDK_YAML.replace("code: ", "code: INTERNAL_ERROR\ncode: "),
        format!("{SDK_YAML}\n---\ncode: INTERNAL_ERROR\nmessage: unknown outcome"),
        format!("{SDK_YAML}\nincomplete: ["),
        "---\ncode: ZONE_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS\nmessage: unknown outcome".into(),
    ] {
        assert!(
            matches!(
                initial_capacity_error(&dir, &request, &detail).await,
                CreateError::Uncertain(_)
            ),
            "{detail}"
        );
    }
    let mut unreadable =
        format!("ERROR: (gcloud.compute.instances.create) {POOL_MESSAGE}").into_bytes();
    unreadable.push(0xff);
    std::fs::write(dir.0.join("refusal"), &unreadable).unwrap();
    assert!(matches!(
        dir.clis().gce_create(&request).await,
        Err(CreateError::Uncertain(_))
    ));
    std::fs::write(dir.0.join("partial"), r#"[{"id":"904281"}]"#).unwrap();
    assert!(matches!(
        initial_capacity_error(&dir, &request, POOL_MESSAGE).await,
        CreateError::Uncertain(_)
    ));
}

#[tokio::test]
async fn incomplete_google_create_output_keeps_the_launch_uncertain() {
    let (dir, request) = google_create_refusal_fixture("google-create-incomplete-output");
    let denial = "ERROR: (gcloud.compute.instances.create) Could not fetch resource:\n - Required 'compute.instances.create' permission for the requested project\n";
    let mut clipped = denial.as_bytes().to_vec();
    clipped.resize(64 * 1024, b' ');
    std::fs::write(dir.0.join("refusal"), clipped).unwrap();
    assert!(matches!(
        dir.clis().gce_create(&request).await,
        Err(CreateError::Uncertain(_))
    ));
    std::fs::write(dir.0.join("refusal"), denial).unwrap();
    std::fs::write(dir.0.join("partial"), r#"[{"id":"904281"}]"#).unwrap();
    assert!(matches!(
        dir.clis().gce_create(&request).await,
        Err(CreateError::Uncertain(_))
    ));
}
