//! P6 supporting tests: bundled catalog + refresh semantics, provider auth
//! modes, secrets hygiene, bundled internal CLIs via PATH, release metadata.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};

fn temp_paths(base: &std::path::Path) -> onesh::paths::XdgPaths {
    onesh::paths::XdgPaths {
        config: base.join("cfg"),
        data: base.join("data"),
        state: base.join("state"),
        cache: base.join("cache"),
    }
}

#[test]
fn bundled_catalog_snapshot_and_lookup() {
    let asset = fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/models.dev.json"
    ))
    .unwrap();
    let actual_sha = onesh::util::sha256_hex(&asset);
    assert_eq!(
        actual_sha,
        onesh::catalog::SNAPSHOT_SHA256,
        "compiled-in snapshot hash must match asset"
    );
    let info = onesh::catalog::bundled_lookup("opencode-go", "deepseek-v4.1-flash")
        .unwrap()
        .expect("opencode-go deepseek-v4.1-flash present in bundled snapshot");
    assert_eq!(info.context_limit, Some(1_000_000));
    assert_eq!(info.reasoning, Some(true));
    assert_eq!(info.interleaved_reasoning, Some(true));
    assert!(info.input_cost.unwrap() > 0.0);
    // defaults for OpenCode routes
    assert_eq!(
        onesh::config::default_base_url("opencode-go"),
        Some("https://opencode.ai/inference/go/openai/v1")
    );
    assert_eq!(
        onesh::config::default_api_key_env("opencode-go"),
        "OPENCODE_API_KEY"
    );
}

#[test]
fn catalog_refresh_success_failure_and_fallback() {
    let tmp = tempfile::TempDir::new().unwrap();
    let paths = temp_paths(tmp.path());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        MockServer::start(|_, req| {
            if req.path == "/api.json" {
                MockResponse::ok_json(json!({
                    "mockp": {
                        "id": "mockp",
                        "models": {
                            "m1": {
                                "limit": {"context": 1234, "output": 100},
                                "cost": {"input": 1.0, "output": 2.0, "cache_read": 0.1},
                                "reasoning": true,
                                "interleaved": {"field": "reasoning_content"}
                            }
                        }
                    }
                }))
            } else {
                MockResponse::status(404, "not found")
            }
        })
        .await
    });
    // Point refresh at the local mock only for this test process.
    std::env::set_var("ONESH_MODELS_URL", format!("{}/api.json", server.base_url));
    let source = rt
        .block_on(onesh::catalog::refresh_catalog_now(&paths))
        .expect("refresh should succeed");
    assert!(source.contains("/api.json"));
    let cache = paths.models_dir().join("models.dev.json");
    assert!(cache.is_file());
    assert_eq!(
        fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let view = rt.block_on(onesh::catalog::load_catalog(&paths, 24, "models.dev"));
    let m1 = view.lookup("mockp", "m1").expect("refreshed model present");
    assert_eq!(m1.context_limit, Some(1234));
    assert_eq!(m1.max_output, Some(100));
    assert_eq!(m1.interleaved_reasoning, Some(true));
    let good_cache = fs::read(&cache).unwrap();

    // Failure (HTTP 500) keeps the existing cached version untouched.
    let server_fail = rt.block_on(async {
        MockServer::start(|_, _| MockResponse::status(500, "catalog down")).await
    });
    std::env::set_var(
        "ONESH_MODELS_URL",
        format!("{}/api.json", server_fail.base_url),
    );
    let err = rt
        .block_on(onesh::catalog::refresh_catalog_now(&paths))
        .unwrap_err();
    assert!(err.to_string().contains("500") || format!("{err:#}").contains("500"));
    assert_eq!(
        fs::read(&cache).unwrap(),
        good_cache,
        "failed refresh keeps cache"
    );
    let view = rt.block_on(onesh::catalog::load_catalog(&paths, 24, "models.dev"));
    assert_eq!(
        view.lookup("mockp", "m1").unwrap().context_limit,
        Some(1234)
    );

    // Invalid JSON also keeps current version.
    let server_bad = rt.block_on(async {
        MockServer::start(|_, _| MockResponse::ok_json(json!({"not": "a catalog"}))).await
    });
    std::env::set_var(
        "ONESH_MODELS_URL",
        format!("{}/api.json", server_bad.base_url),
    );
    let err = rt
        .block_on(onesh::catalog::refresh_catalog_now(&paths))
        .unwrap_err();
    assert!(format!("{err:#}").contains("validating refreshed catalog"));
    assert_eq!(fs::read(&cache).unwrap(), good_cache);

    // Offline/no cache: refresh failure leaves bundled snapshot usable.
    let tmp2 = tempfile::TempDir::new().unwrap();
    let paths2 = temp_paths(tmp2.path());
    let err = rt
        .block_on(onesh::catalog::refresh_catalog_now(&paths2))
        .unwrap_err();
    assert!(format!("{err:#}").contains("500") || format!("{err:#}").contains("catalog"));
    assert!(!paths2.models_dir().join("models.dev.json").exists());
    let view = rt.block_on(onesh::catalog::load_catalog(&paths2, 0, "models.dev"));
    assert!(view.lookup("opencode-go", "deepseek-v4.1-flash").is_some());
    assert!(
        view.source.starts_with("bundled:"),
        "source={}",
        view.source
    );

    // refresh_hours = 0 disables background refresh; load_catalog is offline-safe.
    let before = server.count();
    let _ = rt.block_on(onesh::catalog::load_catalog(&paths, 0, "models.dev"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        server.count(),
        before,
        "refresh_hours=0 must not call network"
    );
    std::env::remove_var("ONESH_MODELS_URL");
    rt.block_on(server.stop());
    rt.block_on(server_fail.stop());
    rt.block_on(server_bad.stop());
}

#[test]
fn auth_command_is_used_and_secret_output_never_logged_or_leaked_to_shell() {
    let env = TestEnv::new();
    let seen_auth = Arc::new(std::sync::Mutex::new(String::new()));
    let sa = seen_auth.clone();
    let tool_results = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let tr = tool_results.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_, req| {
            if classify_request(req) == RequestKind::Main {
                let auth = req
                    .headers
                    .get("authorization")
                    .cloned()
                    .unwrap_or_default();
                *sa.lock().unwrap() = auth;
                let has_assistant = body_messages(req)
                    .iter()
                    .any(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"));
                if !has_assistant {
                    mock_tool_call_response(
                        "c1",
                        "echo custom_env=${ONESHTEST_CUSTOM_KEY:-absent}; echo api_env=${DEEPSEEK_API_KEY:-absent}",
                        false,
                        None,
                    )
                } else {
                    let last = body_messages(req).last().cloned().unwrap_or(Value::Null);
                    tr.lock()
                        .unwrap()
                        .push(last["content"].as_str().unwrap_or("").to_string());
                    mock_text_response("done auth test", None)
                }
            } else {
                mock_text_response("unexpected", None)
            }
        })
        .await
    });
    env.write_config(&format!(
        r#"model = "mock/mock-model"

[providers.mock]
base_url = "{}"
api = "openai"
auth = "api_key"
api_key_env = "ONESHTEST_CUSTOM_KEY"
auth_command = ["sh", "-c", "printf 'auth-token-from-command\\n'"]
context_limit = 64000
send_reasoning_content = false

[models]
refresh_hours = 0

[models.overrides."mock/mock-model"]
context_limit = 64000
"#,
        server.base_url
    ));
    let mut cmd = env.base_command();
    // No env key -> auth_command supplies credentials; provider-specific env
    // must not be exposed to the work shell.
    cmd.env("DEEPSEEK_API_KEY", "secret-from-env-must-not-leak");
    cmd.args(["-p", "check shell env"]);
    let out = run(&mut cmd);
    let stdout = stdout_str(&out);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stderr={stderr}");
    assert_eq!(stdout.trim(), "done auth test");
    assert_eq!(
        *seen_auth.lock().unwrap(),
        "Bearer auth-token-from-command",
        "auth_command stdout used as bearer token"
    );
    let tool_text = tool_results
        .lock()
        .unwrap()
        .first()
        .cloned()
        .unwrap_or_default();
    assert!(
        tool_text.contains("custom_env=absent"),
        "provider auth env leaked: {tool_text}"
    );
    assert!(
        tool_text.contains("api_env=absent"),
        "provider key env leaked: {tool_text}"
    );
    for text in [&stdout, &stderr, &tool_text] {
        assert!(
            !text.contains("auth-token-from-command"),
            "auth output leaked: {text}"
        );
        assert!(
            !text.contains("secret-from-env-must-not-leak"),
            "secret leaked: {text}"
        );
    }

    // Failing auth_command: error must not include captured stdout/stderr.
    let env2 = TestEnv::new();
    env2.write_config(&format!(
        r#"model = "mock/mock-model"

[providers.mock]
base_url = "{}"
api = "openai"
auth = "api_key"
api_key_env = "NONEXISTENT_ONESHTEST_KEY"
auth_command = ["sh", "-c", "echo SUPERSECRET_AUTH_OUTPUT; echo SECRET_ERR >&2; exit 3"]
context_limit = 64000

[models]
refresh_hours = 0

[models.overrides."mock/mock-model"]
context_limit = 64000
"#,
        server.base_url
    ));
    let mut cmd = env2.base_command();
    cmd.args(["-p", "should fail auth"]);
    let out = run(&mut cmd);
    assert!(!out.status.success());
    let all = format!("{}{}", stdout_str(&out), stderr_str(&out));
    assert!(
        all.contains("auth_command") && all.contains("exit"),
        "{all}"
    );
    assert!(
        !all.contains("SUPERSECRET_AUTH_OUTPUT"),
        "auth stdout leaked: {all}"
    );
    assert!(!all.contains("SECRET_ERR"), "auth stderr leaked: {all}");
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn bundled_internal_clis_work_through_shell_path() {
    let env = TestEnv::new();
    fs::create_dir_all(env.workspace.join("src")).unwrap();
    fs::write(env.workspace.join(".git/keep"), "").ok();
    fs::create_dir_all(env.workspace.join(".git")).unwrap();
    fs::write(env.workspace.join("AGENTS.md"), "ROOT INSTRUCTIONS RULE\n").unwrap();
    fs::write(
        env.workspace.join("src/AGENTS.md"),
        "SRC INSTRUCTIONS RULE\n",
    )
    .unwrap();
    fs::write(env.workspace.join("src/file.txt"), "x").unwrap();
    let main_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    mock_tool_call_response(
                        "i1",
                        "instructions src/file.txt; command -v rg; command -v agent; command -v search",
                        false,
                        None,
                    )
                } else {
                    mock_text_response("internal CLIs ok", None)
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["-p", "run instructions"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let reqs = server.requests();
    let second = reqs
        .iter()
        .find(|r| {
            classify_request(r) == RequestKind::Main
                && r.body_json
                    .as_ref()
                    .map(|b| b["messages"].as_array().map(|a| a.len()).unwrap_or(0) > 2)
                    .unwrap_or(false)
        })
        .unwrap();
    let tool_content = last_message(second)["content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        tool_content.contains("ROOT INSTRUCTIONS RULE"),
        "{tool_content}"
    );
    assert!(
        tool_content.contains("SRC INSTRUCTIONS RULE"),
        "{tool_content}"
    );
    assert!(tool_content.contains("AGENTS.md"), "{tool_content}");
    assert!(
        tool_content.contains("bundles/") && tool_content.contains("/agent"),
        "bundled internal CLIs should resolve from bundle PATH: {tool_content}"
    );
    assert!(tool_content.contains("/search"), "{tool_content}");
    assert!(
        !tool_content.contains("exit_code:") && !tool_content.contains("error:"),
        "instructions must exit 0: {tool_content}"
    );
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn release_metadata_matches_bundle_manifest_and_licenses() {
    let manifest = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/bundle.toml")).unwrap();
    assert!(manifest.contains("target = \"x86_64-unknown-linux-gnu\""));
    assert!(manifest.contains("name = \"rg\""));
    let licenses = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/THIRD_PARTY_LICENSES.md"
    ))
    .unwrap();
    for name in ["ripgrep", "fd", "jq", "ast-grep", "sd"] {
        assert!(licenses.contains(name), "license summary missing {name}");
    }
    let manifest_meta = onesh::bundle::embedded_manifest();
    assert_eq!(manifest_meta.len(), 5, "all 5 external assets embedded");
    for (name, _ver, sha, license) in manifest_meta {
        assert!(
            manifest.contains(sha),
            "hash for {name} missing from bundle.toml"
        );
        assert!(
            licenses.contains(sha),
            "hash for {name} missing from THIRD_PARTY_LICENSES.md"
        );
        assert!(!license.is_empty());
    }
    for f in [
        "licenses/ripgrep-LICENSE-MIT",
        "licenses/ripgrep-UNLICENSE",
        "licenses/fd-LICENSE-MIT",
        "licenses/fd-LICENSE-APACHE",
        "licenses/jq-COPYING",
        "licenses/ast-grep-LICENSE",
        "licenses/sd-LICENSE",
    ] {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(f);
        assert!(
            p.is_file() && fs::metadata(&p).unwrap().len() > 100,
            "license file {f}"
        );
    }
    let version_out = std::process::Command::new(onesh_bin())
        .arg("--version")
        .output()
        .unwrap();
    assert!(version_out.status.success());
    let v = String::from_utf8_lossy(&version_out.stdout);
    assert!(v.contains("onesh 0.1.0"));
    assert!(
        !v.contains("rg 16.0.0"),
        "plain --version should stay short: {v}"
    );
    let version_verbose = std::process::Command::new(onesh_bin())
        .args(["--version", "--verbose"])
        .output()
        .unwrap();
    assert!(version_verbose.status.success());
    let v = String::from_utf8_lossy(&version_verbose.stdout);
    assert!(v.contains("onesh 0.1.0"));
    assert!(v.contains("rg 16.0.0"));
    assert!(v.contains("ast-grep 0.51.4"));
}
