//! コミット済みの apps/frontend/openapi.json が、いまのコードの出力と同じかを見る。

#[test]
fn committed_openapi_json_matches_the_exporter() {
    let committed_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../frontend/openapi.json");
    let committed: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&committed_path).expect("read apps/frontend/openapi.json"),
    )
    .expect("parse apps/frontend/openapi.json");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_export_openapi"))
        .output()
        .expect("run export_openapi");
    assert!(output.status.success(), "export_openapi failed: {output:?}");
    let exported: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("parse the exported OpenAPI");

    // 全文（約 1 MB）を出さないよう assert_eq! は使わない
    assert!(
        exported == committed,
        "openapi.json がずれている: cd apps/frontend && pnpm openapi && node_modules/.bin/vp fmt"
    );
}
