//! タスクの依存関係（`tasks relations`）。仕様は `docs/dev/features/tasks/1.core.md` の「依存関係」。

mod common;

use common::*;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, ResponseTemplate};

const TASK_ID: &str = "22222222-2222-4222-8222-222222222222";
const TARGET_ID: &str = "99000000-0000-4000-8000-000000000009";
const RELATION_ID: &str = "77000000-0000-4000-8000-000000000007";

fn task_json(id: &str, seq_id: i32) -> Value {
    let mut task = task_detail_json();
    task["id"] = json!(id);
    task["seq_id"] = json!(seq_id);
    task
}

fn relation_json() -> Value {
    json!({
        "id": RELATION_ID,
        "blocker_task_id": TASK_ID,
        "blocked_task_id": TARGET_ID,
        "created_at": "2026-01-01T00:00:00Z",
    })
}

async fn mount(harness: &Harness, verb: &str, tail: &str, response: ResponseTemplate, times: u64) {
    Mock::given(method(verb))
        .and(path(project_path(tail)))
        .respond_with(response)
        .expect(times)
        .mount(&harness.server)
        .await;
}

async fn mount_project_lookup(harness: &Harness) {
    Mock::given(method("GET"))
        .and(path(format!("/v1/tenants/{TENANT}/projects")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([project_json()])))
        .mount(&harness.server)
        .await;
}

#[tokio::test]
async fn list_reads_the_relations_of_the_task() {
    let mut entry = task_json(TARGET_ID, 9);
    entry["relation_id"] = json!(RELATION_ID);
    for body in [
        json!({
            "parent": task_json("88000000-0000-4000-8000-000000000008", 1),
            "subtasks": [task_json("88000000-0000-4000-8000-000000000009", 2)],
            "blocks": [entry.clone()],
            "blocked_by": [entry],
        }),
        json!({ "parent": null, "subtasks": [], "blocks": [], "blocked_by": [] }),
    ] {
        let harness = harness().await;
        mount_project_lookup(&harness).await;
        let ok = ResponseTemplate::new(200).set_body_json(body);
        mount(&harness, "GET", "tasks/APP-7/relations", ok, 2).await;
        for argv in [
            vec!["task", "tasks", "relations", "list", "APP-7"],
            vec!["task", "tasks", "relations", "list", "APP-7", "--json"],
        ] {
            assert_eq!(harness.run(&argv).await.unwrap(), 0, "{argv:?}");
        }
    }
}

/// 相手の `KEY-N` は詳細を引いて UUID で送り、方向は指定のまま送る。
#[tokio::test]
async fn add_posts_the_direction_and_the_uuid_of_a_key_target() {
    for relation_type in ["blocks", "blocked_by"] {
        let harness = harness().await;
        mount_project_lookup(&harness).await;
        let found = ResponseTemplate::new(200).set_body_json(task_json(TARGET_ID, 9));
        mount(&harness, "GET", "tasks/APP-9", found, 1).await;
        Mock::given(method("POST"))
            .and(path(project_path("tasks/APP-7/relations")))
            .and(body_json(
                json!({ "type": relation_type, "target_task_id": TARGET_ID }),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(relation_json()))
            .expect(1)
            .mount(&harness.server)
            .await;

        let code = harness
            .run(&[
                "task",
                "tasks",
                "relations",
                "add",
                "APP-7",
                "APP-9",
                "--type",
                relation_type,
            ])
            .await
            .unwrap();
        assert_eq!(code, 0);
    }
}

/// UUID の相手は引かずに送る（`read:task` の無いトークンでも追加できる）。
#[tokio::test]
async fn add_does_not_look_up_a_uuid_target() {
    let harness = harness().await;
    mount_project_lookup(&harness).await;
    let target = project_path(&format!("tasks/{TARGET_ID}"));
    let created = ResponseTemplate::new(201).set_body_json(relation_json());
    mount(&harness, "POST", "tasks/APP-7/relations", created, 1).await;

    let code = harness
        .run(&[
            "task",
            "tasks",
            "relations",
            "add",
            "APP-7",
            TARGET_ID,
            "--type",
            "blocks",
            "--json",
        ])
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert_eq!(harness.calls_to(&target).await, 0);
}

/// 相手が引けなければ（別プロジェクトのキーもここで 404 になる）追加を送らない。
#[tokio::test]
async fn add_sends_nothing_when_the_target_cannot_be_resolved() {
    let harness = harness().await;
    mount_project_lookup(&harness).await;
    let missing = ResponseTemplate::new(404).set_body_json(json!({ "message": "not-found" }));
    mount(&harness, "GET", "tasks/OTHER-9", missing, 1).await;

    let add = |target: &'static str| {
        [
            "task",
            "tasks",
            "relations",
            "add",
            "APP-7",
            target,
            "--type",
            "blocks",
        ]
    };
    let err = harness.run(&add("OTHER-9")).await.unwrap_err();
    assert_eq!(err.exit_code, 5);
    let err = harness.run(&add("bad")).await.unwrap_err();
    assert_eq!(err.exit_code, 2);
    assert_eq!(
        harness
            .calls_to(&project_path("tasks/APP-7/relations"))
            .await,
        0
    );
}

#[tokio::test]
async fn refusals_of_the_api_are_failures() {
    for (status, message, exit_code) in [
        (403, "forbidden", 4),
        (404, "not-found", 5),
        (409, "conflict", 1),
        (500, "internal-server-error", 1),
    ] {
        let harness = harness().await;
        mount_project_lookup(&harness).await;
        let refusal = || ResponseTemplate::new(status).set_body_json(json!({ "message": message }));
        let remove = format!("tasks/APP-7/relations/{RELATION_ID}");
        mount(&harness, "GET", "tasks/APP-7/relations", refusal(), 1).await;
        mount(&harness, "POST", "tasks/APP-7/relations", refusal(), 1).await;
        mount(&harness, "DELETE", &remove, refusal(), 1).await;

        let base = ["task", "tasks", "relations"];
        for rest in [
            vec!["list", "APP-7"],
            vec!["add", "APP-7", TARGET_ID, "--type", "blocks"],
            vec!["remove", "APP-7", RELATION_ID],
        ] {
            let argv: Vec<&str> = base.iter().copied().chain(rest).collect();
            let err = harness.run(&argv).await.unwrap_err();
            assert_eq!(err.exit_code, exit_code, "{status} {argv:?}");
        }
    }
}

#[tokio::test]
async fn remove_deletes_the_relation_by_its_id() {
    let harness = harness().await;
    mount_project_lookup(&harness).await;
    let tail = format!("tasks/APP-7/relations/{RELATION_ID}");
    mount(&harness, "DELETE", &tail, ResponseTemplate::new(204), 2).await;

    for extra in [&[][..], &["--json"][..]] {
        let mut argv = vec!["task", "tasks", "relations", "remove", "APP-7", RELATION_ID];
        argv.extend(extra);
        assert_eq!(harness.run(&argv).await.unwrap(), 0);
    }
}

#[test]
fn the_direction_and_the_relation_id_are_checked_before_anything_is_sent() {
    let parse = |args: &[&str]| {
        task_cli::cli::Cli::parse_args(
            ["task", "tasks", "relations"]
                .iter()
                .chain(args)
                .map(|arg| arg.to_string()),
        )
    };
    assert!(parse(&["add", "APP-7", "APP-9", "--type", "blocks"]).is_ok());
    assert!(parse(&["add", "APP-7", "APP-9", "--type", "parent"]).is_err());
    assert!(parse(&["add", "APP-7", "APP-9"]).is_err());
    assert!(parse(&["remove", "APP-7", RELATION_ID]).is_ok());
    assert!(parse(&["remove", "APP-7", "APP-9"]).is_err());
}
