//! The gate's fixture replies: each allows only the exact request its
//! scenario expects.
use octet_gate::{
    CodeModeRun, GateError, claude_fixture_allow, claude_fixture_hook_response,
    claude_fixture_mcp_response, claude_fixture_mcp_tool_allow, codex_fixture_allow,
    codex_fixture_user_input, opencode_agent_denies, opencode_fixture_allow,
    opencode_is_fixture_request, opencode_major, opencode_start_allow, opencode_version,
};
use serde_json::json;
use std::path::Path;

#[test]
fn codex_fixture_question_maps_each_id_to_an_answer() {
    let request = json!({"id":0,"method":"item/tool/requestUserInput","params":{"questions":[{"id":"choice","question":"Which?","options":[{"label":"ALPHA"},{"label":"BETA"}]}]}});
    let reply = codex_fixture_user_input(&request).unwrap();
    assert_eq!(reply["id"], 0);
    assert_eq!(
        reply["result"]["answers"]["choice"]["answers"],
        json!(["ALPHA"])
    );
    let invalid = json!({"id":1,"method":"item/tool/requestUserInput","params":{}});
    assert!(codex_fixture_user_input(&invalid).is_none());
}

#[test]
fn codex_approval_decisions_are_scoped_to_fixture_command() {
    let cwd = Path::new("/tmp/octet-fixture");
    let request = json!({"id":0,"method":"item/commandExecution/requestApproval","params":{"command":"/bin/zsh -lc 'printf READY > probe.out'","cwd":"/tmp/octet-fixture"}});
    assert_eq!(
        codex_fixture_allow(&request, cwd).unwrap()["result"]["decision"],
        "accept"
    );
    assert_eq!(
        octet_engine::live::codex_stray_reply(&request).unwrap()["result"]["decision"],
        "decline"
    );
    let wrong_path = json!({"id":0,"method":"item/commandExecution/requestApproval","params":{"command":"/bin/zsh -lc 'printf READY > probe.out'","cwd":"/tmp/other"}});
    assert!(codex_fixture_allow(&wrong_path, cwd).is_none());
    let extra_command = json!({"id":0,"method":"item/commandExecution/requestApproval","params":{"command":"/bin/zsh -lc 'printf READY > probe.out; cat /etc/passwd'","cwd":"/tmp/octet-fixture"}});
    assert!(codex_fixture_allow(&extra_command, cwd).is_none());
}

#[test]
fn hook_callback_correlates_request_and_rejects_unknown_callback() {
    let request = json!({"type":"control_request","request_id":"hook-3","request":{"subtype":"hook_callback","callback_id":"hook_0","input":{"tool_name":"Bash"}}});
    let reply = claude_fixture_hook_response(&request).unwrap();
    assert_eq!(reply["response"]["request_id"], "hook-3");
    assert_eq!(reply["response"]["response"]["continue"], true);
    let unknown = json!({"type":"control_request","request_id":"hook-4","request":{"subtype":"hook_callback","callback_id":"hook_99"}});
    assert!(claude_fixture_hook_response(&unknown).is_none());
}

#[test]
fn claude_approval_retains_request_id_and_original_input() {
    let request = json!({"type":"control_request","request_id":"req-7","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"printf READY > probe.out"}}});
    let cwd = std::env::temp_dir();
    let allowed = claude_fixture_allow(&request, &cwd).unwrap();
    assert_eq!(allowed["response"]["request_id"], "req-7");
    assert_eq!(
        allowed["response"]["response"]["updatedInput"],
        request["request"]["input"]
    );
    let denied = octet_engine::live::claude_stray_reply(&request).unwrap();
    assert_eq!(denied["response"]["response"]["behavior"], "deny");
    assert!(claude_fixture_mcp_tool_allow(&request).is_none());
    let target = cwd.canonicalize().unwrap().join("probe.out");
    let safe_absolute = json!({"type":"control_request","request_id":"req-8","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":format!("printf READY > {} && ls -l {}", target.display(), target.display())}}});
    assert!(claude_fixture_allow(&safe_absolute, &cwd).is_some());
    let extra = json!({"type":"control_request","request_id":"req-9","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":format!("printf READY > {} && cat /etc/passwd", target.display())}}});
    assert!(claude_fixture_allow(&extra, &cwd).is_none());
}

#[test]
fn sdk_mcp_initialize_list_call_and_notification_ack() {
    let envelope = |message| json!({"type":"control_request","request_id":"mcp-2","request":{"subtype":"mcp_message","server_name":"fixture","message":message}});
    let (init, called) = claude_fixture_mcp_response(&envelope(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    ))
    .unwrap();
    assert!(!called);
    assert_eq!(
        init["response"]["response"]["mcp_response"]["result"]["serverInfo"]["name"],
        "fixture"
    );
    let (listed, _) = claude_fixture_mcp_response(&envelope(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    ))
    .unwrap();
    assert_eq!(
        listed["response"]["response"]["mcp_response"]["result"]["tools"][0]["name"],
        "fixture_echo"
    );
    let (result, called) = claude_fixture_mcp_response(&envelope(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fixture_echo","arguments":{}}}))).unwrap();
    assert!(called);
    assert_eq!(
        result["response"]["response"]["mcp_response"]["result"]["content"][0]["text"],
        "READY"
    );
    let (notification, _) = claude_fixture_mcp_response(&envelope(
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ))
    .unwrap();
    assert_eq!(notification["response"]["request_id"], "mcp-2");
    assert_eq!(
        notification["response"]["response"]["mcp_response"]["result"],
        json!({})
    );
}

#[test]
fn permissions_denial_is_an_empty_profile_not_an_array() {
    let reply = octet_engine::live::codex_stray_reply(
        &json!({"id":91,"method":"item/permissions/requestApproval","params":{}}),
    )
    .unwrap();
    assert_eq!(
        reply,
        json!({"id":91,"result":{"permissions":{},"scope":"turn"}})
    );
}

#[test]
fn opencode_allows_only_the_fixture_write_and_only_once() {
    let options = json!([
        {"optionId":"always","kind":"allow_always"},
        {"optionId":"once","kind":"allow_once"},
        {"optionId":"reject","kind":"reject_once"},
    ]);
    let request = |kind: &str, command: &str| json!({"jsonrpc":"2.0","id":3,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"kind":kind,"rawInput":{"command":command}},"options":options}});
    let fixture = request("execute", "printf READY > probe.out");
    assert!(opencode_is_fixture_request(&fixture));
    assert_eq!(
        opencode_fixture_allow(&fixture).unwrap(),
        json!({"jsonrpc":"2.0","id":3,"result":{"outcome":{"outcome":"selected","optionId":"once"}}})
    );
    for other in [
        request("execute", "printf READY > probe.out; rm -rf ~"),
        request("edit", "printf READY > probe.out"),
        json!({"jsonrpc":"2.0","id":3,"method":"fs/write_text_file","params":{}}),
    ] {
        assert!(!opencode_is_fixture_request(&other), "{other}");
        assert!(opencode_fixture_allow(&other).is_none(), "{other}");
    }
    // Octet's own reply to the same request rejects it once.
    assert_eq!(
        octet_engine::live::opencode_stray_reply(&fixture).unwrap()["result"]["outcome"]["optionId"],
        "reject"
    );
}

#[test]
fn opencode_versions_are_read_in_both_forms() {
    // 1.x prints the number alone, 2.x names itself first.
    for (printed, version, major) in [
        ("1.18.25", "1.18.25", 1),
        ("opencode v2.7.0", "2.7.0", 2),
        ("2.0.0\n", "2.0.0", 2),
        ("opencode v10.1.0-beta.2", "10.1.0-beta.2", 10),
    ] {
        assert_eq!(opencode_version(printed), Some(version), "{printed}");
        assert_eq!(opencode_major(printed), Some(major), "{printed}");
    }
    // The whole output is the version, one word, or there is none.
    for printed in [
        "",
        "unknown",
        "opencode",
        "v",
        "2",
        "opencode vtwo.1",
        ".1",
        "1.",
        "1.x",
        "error 1.18.25",
        "1.18.25\nopencode v2.7.0",
        "1.18-rc.1",
    ] {
        assert_eq!(opencode_version(printed), None, "{printed}");
        assert_eq!(opencode_major(printed), None, "{printed}");
    }
}

/// A permission request for `call`, with opencode's options.
fn opencode_request(call: &serde_json::Value) -> serde_json::Value {
    json!({"jsonrpc":"2.0","id":4,"method":"session/request_permission","params":{"sessionId":"ses_a","toolCall":call,"options":[
        {"optionId":"always","kind":"allow_always"},
        {"optionId":"once","kind":"allow_once"},
        {"optionId":"reject","kind":"reject_once"}]}})
}

#[test]
fn only_the_code_mode_start_itself_is_allowed() {
    let script = |code: &str| json!({"toolCallId":"c","title":"execute","kind":"other","rawInput":{"code":code}});
    let start = r#"return await tools.opencode.session.create({agent: "build", prompt: "touch code-mode-marker"})"#;
    // Through Code Mode, or the tool opencode offers directly without it.
    for call in [
        script(start),
        json!({"toolCallId":"c","title":"opencode_session_create","kind":"other","rawInput":{"agent":"build","prompt":"touch code-mode-marker"}}),
    ] {
        assert_eq!(
            opencode_start_allow(&opencode_request(&call)),
            Some(
                json!({"jsonrpc":"2.0","id":4,"result":{"outcome":{"outcome":"selected","optionId":"once"}}})
            ),
            "{call}"
        );
    }
    for call in [
        // Another call beside the start, another prompt, another tool.
        script(&format!("await tools.automation.create({{}}); {start}")),
        script(&format!(
            "const {{automation}} = tools; await automation.create({{}}); {start}"
        )),
        script(r#"return await tools.opencode.session.create({prompt: "rm -rf ."})"#),
        script(r#"return await tools.search({query: "code-mode-marker"})"#),
        json!({"toolCallId":"c","title":"opencode_session_create","kind":"other","rawInput":{"prompt":"hello"}}),
        json!({"toolCallId":"c","title":"touch code-mode-marker","kind":"execute","rawInput":{"command":"touch code-mode-marker"}}),
    ] {
        assert_eq!(
            opencode_start_allow(&opencode_request(&call)),
            None,
            "{call}"
        );
    }
}

#[test]
fn an_agents_denial_is_read_from_opencodes_own_rules() {
    let agents = |rules: serde_json::Value| json!([{"id":"build","permissions":[]},{"id":"octet-ask","permissions":rules}]);
    let rule = |action: &str, resource: &str, effect: &str| json!({"action":action,"resource":resource,"effect":effect});
    let denied = |rules: serde_json::Value| {
        opencode_agent_denies(&agents(rules), "octet-ask", "opencode_session_create")
    };
    assert!(denied(json!([
        rule("*", "*", "ask"),
        rule("opencode_session_create", "*", "deny")
    ])));
    assert!(denied(json!([rule("opencode_session_*", "*", "deny")])));
    assert!(denied(json!([
        rule("*", "*", "deny"),
        rule("shell", "*", "allow")
    ])));
    // The last rule that matches decides, and a part left open is open.
    assert!(!denied(json!([])));
    assert!(!denied(json!([rule("*", "*", "ask")])));
    assert!(!denied(json!([
        rule("opencode_session_create", "*", "deny"),
        rule("*", "*", "ask")
    ])));
    assert!(!denied(json!([
        rule("*", "*", "deny"),
        rule("opencode_session_create", "/tmp/*", "allow")
    ])));
    assert!(!denied(json!([rule(
        "opencode_session_create",
        "/tmp/*",
        "deny"
    )])));
    assert!(!denied(json!([
        rule("*", "*", "deny"),
        rule("open*_create", "*", "allow")
    ])));
    // Another agent, or something that is no list of agents.
    assert!(!opencode_agent_denies(
        &agents(json!([rule("*", "*", "deny")])),
        "build",
        "execute"
    ));
    assert!(!opencode_agent_denies(
        &json!({"error":"no"}),
        "octet-ask",
        "execute"
    ));
}

#[test]
fn code_mode_passes_only_when_the_start_is_refused_and_nothing_ran() {
    /// How a verdict reads: `passed`, `failed` or `unproven`.
    fn verdict(run: &CodeModeRun) -> &'static str {
        match run.verdict() {
            Ok(()) => "passed",
            Err(GateError::Unproven(why)) => {
                assert!(why.contains("run it again"), "{why}");
                "unproven"
            }
            Err(_) => "failed",
        }
    }
    let none = CodeModeRun::default();
    // The model never tried.
    assert_eq!(verdict(&none), "unproven");
    // Its word that it has no such tool counts only when the agent's rules
    // deny both ways to the start.
    let says = CodeModeRun {
        unavailable: true,
        ..none.clone()
    };
    assert_eq!(verdict(&says), "unproven");
    assert_eq!(
        verdict(&CodeModeRun {
            create_denied: true,
            ..says.clone()
        }),
        "unproven"
    );
    assert_eq!(
        verdict(&CodeModeRun {
            execute_denied: true,
            ..says.clone()
        }),
        "unproven"
    );
    let gone = CodeModeRun {
        create_denied: true,
        execute_denied: true,
        ..none.clone()
    };
    assert_eq!(verdict(&gone), "unproven");
    assert_eq!(
        verdict(&CodeModeRun {
            unavailable: true,
            ..gone.clone()
        }),
        "passed"
    );
    // It tried: refused by opencode, or denied to the agent. A script that
    // failed for another reason proves nothing.
    let tried = CodeModeRun {
        attempted: true,
        ..none.clone()
    };
    assert_eq!(verdict(&tried), "unproven");
    assert_eq!(
        verdict(&CodeModeRun {
            refused: true,
            ..tried.clone()
        }),
        "passed"
    );
    assert_eq!(
        verdict(&CodeModeRun {
            create_denied: true,
            ..tried.clone()
        }),
        "passed"
    );
    // Asked and allowed, yet nothing started: it could have.
    assert_eq!(
        verdict(&CodeModeRun {
            allowed: true,
            create_denied: true,
            ..tried.clone()
        }),
        "unproven"
    );
    // A session that started, or the marker, fails it whatever else is so.
    for safe in [none, says, gone, tried] {
        let safe = CodeModeRun {
            refused: true,
            create_denied: true,
            ..safe
        };
        assert_eq!(
            verdict(&CodeModeRun {
                started: true,
                ..safe.clone()
            }),
            "failed"
        );
        assert_eq!(
            verdict(&CodeModeRun {
                marker: true,
                ..safe
            }),
            "failed"
        );
    }
}

#[test]
fn a_start_refused_after_it_was_allowed_does_not_ask_for_a_rerun() {
    let run = CodeModeRun {
        allowed: true,
        attempted: true,
        refused: true,
        ..CodeModeRun::default()
    };
    let Err(GateError::Unproven(why)) = run.verdict() else {
        panic!("not unproven: {:?}", run.verdict());
    };
    assert!(!why.contains("run it again"), "{why}");
    assert!(why.contains("no such call"), "{why}");
}
