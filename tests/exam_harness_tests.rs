use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use laravel::Application;
use laravel::testing::prelude::*;
use serde_json::Value;

use sgu_papshev_exam_harness::acp::client::{AcpConfig, AcpManager};
use sgu_papshev_exam_harness::acp::prompts::{
    TutorMode, UserMessageBlock, build_ask_prompt, build_global_initial_prompt,
    build_global_recovery_prompt, build_recovery_prompt, clean_user_message_for_prompt,
    decode_user_message_meta, decode_user_message_with_quote, encode_user_message_with_quote,
    encode_user_message_with_quote_ref, parse_user_message_blocks, render_user_message_html,
};
use sgu_papshev_exam_harness::acp::protocol::{
    AcpStatus, PromptImage, StreamEvent, build_permission_response,
    build_session_prompt_request_with_images, parse_config_catalog, parse_session_update,
};
use sgu_papshev_exam_harness::acp::turns::{TurnRegistry, TurnStatus, spawn_acp_turn};
use sgu_papshev_exam_harness::db::models::GLOBAL_CHAT_QUESTION_ID;
use sgu_papshev_exam_harness::db::{repo, seeder};
use sgu_papshev_exam_harness::domain::coverage::{StudyPhase, compute_coverage};
use sgu_papshev_exam_harness::domain::scheduler::{PaceRole, PhaseMode, build_schedule};
use sgu_papshev_exam_harness::domain::tickets::build_tickets;
use sgu_papshev_exam_harness::domain::typst_render::{
    extract_question_notes_text, render_question_notes, render_typst_to_html,
};

fn test_app() -> Application {
    sgu_papshev_exam_harness::app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", "sqlite::memory:")
        .refresh_database()
        .create()
}

#[laravel::test(app = test_app)]
async fn test_baseline_seed_and_coverage_matches_familiarity_json() {
    let questions = repo::list_questions_with_subs().await.unwrap();
    assert_eq!(questions.len(), 40);

    let total_subs: usize = questions.iter().map(|q| q.total_subs).sum();
    assert_eq!(total_subs, 168);

    let q7 = questions.iter().find(|q| q.id == 7).unwrap();
    let q7_titles: Vec<&str> = q7.subquestions.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(
        q7_titles,
        vec![
            "Определение технического задания",
            "Что техническое задание фиксирует",
            "Какими должны быть требования",
            "Стандарты",
            "Основные 9 разделов ТЗ по ГОСТ 34.602-89 и их краткое содержание",
        ]
    );

    let cov = compute_coverage(&questions);
    assert_eq!(cov.overall.total, 168);
    assert_eq!(cov.overall.surf_count, 64);
    assert_eq!(cov.overall.deep_count, 35);
    assert_eq!(cov.overall.surf_pct, 38);
    assert_eq!(cov.overall.deep_pct, 21);
    assert_eq!(cov.active_phase, StudyPhase::Surface);

    let seed_raw = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/familiarity.json"),
    )
    .unwrap();
    let seed_json: Value = serde_json::from_str(&seed_raw).unwrap();

    for tc in &cov.by_type {
        let expected = &seed_json["coverage"]["by_type"][&tc.key];
        assert_eq!(tc.coverage.total, expected["total"].as_u64().unwrap() as usize);
        assert_eq!(tc.coverage.surf_count, expected["surf"].as_u64().unwrap() as usize);
        assert_eq!(tc.coverage.deep_count, expected["deep"].as_u64().unwrap() as usize);
        assert_eq!(tc.coverage.surf_pct, expected["surf_pct"].as_u64().unwrap() as usize);
        assert_eq!(tc.coverage.deep_pct, expected["deep_pct"].as_u64().unwrap() as usize);
    }

    let exported = seeder::export_familiarity_json(&questions);
    assert_eq!(exported["coverage"]["raw_code"], seed_json["coverage"]["raw_code"]);
    assert_eq!(exported["coverage"]["surf"], 64);
    assert_eq!(exported["coverage"]["deep"], 35);
}

#[laravel::test(app = test_app)]
async fn test_anti_burnout_scheduler_invariants() {
    let questions = repo::list_questions_with_subs().await.unwrap();
    let cov = compute_coverage(&questions);
    let now = Utc::now();

    let plan = build_schedule(&questions, &[], &cov, PhaseMode::Auto, now);
    assert_eq!(plan.effective_phase, StudyPhase::Surface);
    assert!(!plan.all_done);

    let mut all_items = Vec::new();
    if let Some(spot) = &plan.spotlight {
        all_items.push(spot.clone());
    }
    all_items.extend(plan.queue.clone());

    // Every item in Phase 1 has at least one unknown subquestion
    for item in &all_items {
        assert!(item.question.unknown_count() > 0);
    }

    // No two гигадрочный questions appear consecutively while non-heavy remain
    for idx in 0..all_items.len().saturating_sub(1) {
        let curr = &all_items[idx];
        let next = &all_items[idx + 1];
        let remaining_non_heavy = all_items[idx + 1..]
            .iter()
            .any(|it| it.question.grind != "гигадрочный");
        if curr.question.grind == "гигадрочный" && remaining_non_heavy {
            assert_ne!(
                next.question.grind, "гигадрочный",
                "two гигадрочный questions scheduled back-to-back at slots {idx} and {}",
                idx + 1
            );
            // If fun remains, recovery slot immediately follows heavy
            let remaining_fun = all_items[idx + 1..]
                .iter()
                .any(|it| it.question.grind == "фановый");
            if remaining_fun {
                assert_eq!(next.question.grind, "фановый");
                assert_eq!(next.pace_role, PaceRole::Recovery);
            }
        }
    }

    // Never more than 2 consecutive non-fun questions while fun questions remain
    let mut consecutive_non_fun = 0usize;
    for (idx, item) in all_items.iter().enumerate() {
        let remaining_fun = all_items[idx..]
            .iter()
            .any(|it| it.question.grind == "фановый");
        if item.question.grind == "фановый" {
            consecutive_non_fun = 0;
        } else {
            if remaining_fun {
                assert!(
                    consecutive_non_fun < 2,
                    "more than 2 consecutive non-fun questions before fun breather at idx {idx}"
                );
            }
            consecutive_non_fun += 1;
        }
    }

    // Structure-not-deducible question recommends its is_structure subquestion first
    let q1_item = all_items.iter().find(|it| it.question.id == 1).unwrap();
    assert!(q1_item.needs_structure_first);
    assert_eq!(q1_item.next_subquestion.as_ref().unwrap().id, "1.1");
    assert!(q1_item.next_subquestion.as_ref().unwrap().is_structure);

    // Recent skip penalty lowers base score
    let q_spot_id = plan.spotlight.as_ref().unwrap().question.id;
    repo::record_study_event(q_spot_id, None, "queue_skip", None, None)
        .await
        .unwrap();
    let events = repo::recent_study_events(20).await.unwrap();
    let plan_after_skip = build_schedule(&questions, &events, &cov, PhaseMode::Auto, Utc::now());
    assert_ne!(
        plan_after_skip.spotlight.as_ref().unwrap().question.id,
        q_spot_id
    );

    // Phase 2 selects questions with deep_count < total_subs
    let deep_plan = build_schedule(&questions, &[], &cov, PhaseMode::Deep, now);
    assert_eq!(deep_plan.effective_phase, StudyPhase::Deep);
    assert!(deep_plan.spotlight.is_some());
}

#[test]
fn test_typst_notes_renderer_and_escaping() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let html_01 = render_question_notes(
        "Понятие информационной системы, виды информационных систем. Классификация информационных систем",
        &["data/tickets/sections/01.typ".to_string()],
        &base,
    );
    assert!(html_01.contains("<h3>Понятие информационной системы"));
    assert!(html_01.contains("<strong>Коробочное ПО</strong>"));
    assert!(!html_01.contains("Диаграмма состояний"));
    assert!(!html_01.contains("1-1.png"));

    let html_state_diag = render_question_notes(
        "Диаграмма состояний",
        &["data/tickets/sections/01.typ".to_string()],
        &base,
    );
    assert!(html_state_diag.contains("<h3>Диаграмма состояний</h3>"));
    assert!(html_state_diag.contains(r#"src="/ticket-images/1-1.png""#));
    assert!(html_state_diag.contains("<u>состояниях</u>"));
    assert!(!html_state_diag.contains("Коробочное ПО"));

    // Shared diagram question 23 uses standalone use-case-diagram.typ (no sibling ticket sections)
    let html_23 = render_question_notes(
        "Диаграмма прецедентов (диаграмма вариантов использования). Уровни прецедентов. Нотация диаграмм прецедентов. Прецеденты и сценарии. Отношения включения и расширения",
        &[
            "data/tickets/sections/use-case-diagram.typ".to_string(),
            "data/tickets/sections/17.typ".to_string(),
            "data/tickets/sections/20.typ".to_string(),
        ],
        &base,
    );
    assert!(html_23.contains("Диаграмма прецедентов"));
    assert!(html_23.contains(r#"src="/ticket-images/17-use-case-example.png""#));
    assert!(html_23.contains(r#"src="/ticket-images/17-actor.png""#));
    assert!(!html_23.contains("Компоновщик"));
    assert!(!html_23.contains("SOLID"));

    // Typst definition list (`/ Term: description`) from Q20 in 15.typ (without Q34 Фасад)
    let html_20 = render_question_notes(
        "Язык UML. Основные виды диаграмм. Строительные блоки UML",
        &["data/tickets/sections/15.typ".to_string()],
        &base,
    );
    assert!(html_20.contains(r#"<div class="typst-def"><strong>Структурные диаграммы</strong> — "#));
    assert!(!html_20.contains("/ Структурные диаграммы:"));
    assert!(!html_20.contains("class VideoFile:"));

    // Fenced Python code block from Q34 Фасад in 15.typ (without Q20 UML)
    let html_34 = render_question_notes(
        "Паттерн «Фасад». Пример решаемой на основе данного шаблона задачи",
        &["data/tickets/sections/15.typ".to_string()],
        &base,
    );
    assert!(html_34.contains(r#"<pre class="typst-code"><code class="language-python">"#));
    assert!(html_34.contains("class VideoFile:\n    def __init__(self, filename):"));
    assert!(!html_34.contains("```python"));
    assert!(!html_34.contains("Структурные диаграммы"));

    // XSS escaping check
    let unsafe_html = render_typst_to_html("== <script>alert(1)</script>\n\nТекст *жирный* `code`");
    assert!(!unsafe_html.contains("<script>"));
    assert!(unsafe_html.contains("&lt;script&gt;"));
    assert!(unsafe_html.contains("<strong>жирный</strong>"));
    assert!(unsafe_html.contains("<code>code</code>"));
}

#[laravel::test(app = test_app)]
async fn test_all_40_questions_render_strictly_their_own_section() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let questions = repo::list_questions_with_subs().await.unwrap();
    assert_eq!(questions.len(), 40);

    // Verify no two questions sharing the same single numbered ticket file ever resolve to the same section
    let mut rendered_by_id = std::collections::HashMap::new();
    for q in &questions {
        let html = render_question_notes(&q.title, &q.source_files, &base);
        let text = extract_question_notes_text(&q.title, &q.source_files, &base);

        assert!(
            html.len() > 100,
            "Q{} ({}) rendered unexpectedly short HTML: {}",
            q.id,
            q.title,
            html
        );
        assert!(
            text.len() > 80,
            "Q{} ({}) extracted unexpectedly short text",
            q.id,
            q.title
        );

        let h3_count = html.matches("<h3>").count();
        assert_eq!(
            h3_count, 1,
            "Q{} ({}) should contain exactly 1 top-level <h3> section heading, got {h3_count}",
            q.id, q.title
        );
        assert!(
            !html.contains("#let activity-diagram-notation"),
            "Q{} leaked raw #let directive",
            q.id
        );
        assert!(
            !html.contains("#ref(label-text)"),
            "Q{} leaked raw #ref(label-text)",
            q.id
        );
        assert!(
            !html.contains("#label-text"),
            "Q{} leaked raw #label-text",
            q.id
        );
        rendered_by_id.insert(q.id, html);
    }

    for i in 0..questions.len() {
        for j in (i + 1)..questions.len() {
            let a = &questions[i];
            let b = &questions[j];
            assert_ne!(
                rendered_by_id[&a.id], rendered_by_id[&b.id],
                "Q{} ({}) and Q{} ({}) resolved to identical notes!",
                a.id, a.title, b.id, b.title
            );
        }
    }

    let get_q = |id: i64| questions.iter().find(|q| q.id == id).unwrap();

    // Ticket 06: Q6 (Стандарты) vs Q31 (Паттерн Состояние)
    let q6 = get_q(6);
    let q6_html = render_question_notes(&q6.title, &q6.source_files, &base);
    let q6_text = extract_question_notes_text(&q6.title, &q6.source_files, &base);
    assert!(q6_html.contains("ГОСТ 34.601-90"));
    assert!(!q6_html.contains("AudioPlayer"));
    assert!(!q6_html.contains("Состояние"));
    assert!(!q6_text.contains("AudioPlayer"));

    let q31 = get_q(31);
    let q31_html = render_question_notes(&q31.title, &q31.source_files, &base);
    assert!(q31_html.contains("AudioPlayer"));
    assert!(!q31_html.contains("ГОСТ 34.601-90"));

    // Ticket 19 & 21: Q15 (GRASP) vs Q24 (Диаграмма деятельности)
    let q15 = get_q(15);
    let q15_html = render_question_notes(&q15.title, &q15.source_files, &base);
    assert!(q15_html.contains("GRASP"));
    assert!(!q15_html.contains("Диаграмма деятельности"));

    let q24 = get_q(24);
    let q24_html = render_question_notes(&q24.title, &q24.source_files, &base);
    assert!(q24_html.contains("Составная активность"));
    assert!(q24_html.contains("/ticket-images/19-1.png"));
    assert!(!q24_html.contains("GRASP"));
    assert!(!q24_html.contains("Порождающие"));

    // Shared diagram Q21 (Диаграмма последовательности)
    let q21 = get_q(21);
    let q21_html = render_question_notes(&q21.title, &q21.source_files, &base);
    assert!(q21_html.contains("Диаграмма последовательности"));
    assert!(q21_html.contains("/ticket-images/18-1.png"));
    assert!(!q21_html.contains("Закон Деметры"));
    assert!(!q21_html.contains("Антипаттерны"));

    // Ticket 13: Q37 (Шаблонный метод — heading has no guillemets and capital М)
    let q37 = get_q(37);
    let q37_html = render_question_notes(&q37.title, &q37.source_files, &base);
    assert!(q37_html.contains("Шаблонный"));
    assert!(!q37_html.contains("Зависимость (Dependency)"));
}

#[test]
fn test_tickets_summary_count_and_readiness() {
    let raw = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/questions.json"),
    )
    .unwrap();
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed["total_tickets"], 22);

    // Verify build_tickets creates all 22 tickets cleanly
    let tickets = build_tickets(&[]);
    assert_eq!(tickets.len(), 22);
    assert_eq!(tickets[0].number, 1);
    assert_eq!(tickets[21].number, 22);
}

#[test]
fn test_acp_protocol_parsers_and_permissions() {
    let update = serde_json::json!({
        "sessionId": "sess-1",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "Привет" }
        }
    });
    assert_eq!(
        parse_session_update(&update),
        Some(("sess-1".to_string(), StreamEvent::Chunk("Привет".to_string())))
    );

    let thought = serde_json::json!({
        "sessionId": "sess-1",
        "update": {
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "Думаю" }
        }
    });
    assert_eq!(
        parse_session_update(&thought),
        Some(("sess-1".to_string(), StreamEvent::Thought("Думаю".to_string())))
    );

    let perm_read = serde_json::json!({
        "toolCall": { "kind": "read" },
        "options": [
            { "kind": "allow_once", "optionId": "opt-allow" },
            { "kind": "reject_once", "optionId": "opt-reject" }
        ]
    });
    let resp_read = build_permission_response(&serde_json::json!(99), &perm_read);
    assert_eq!(resp_read["result"]["outcome"]["optionId"], "opt-allow");

    let perm_write = serde_json::json!({
        "toolCall": { "kind": "edit" },
        "options": [
            { "kind": "allow_once", "optionId": "opt-allow" },
            { "kind": "reject_once", "optionId": "opt-reject" }
        ]
    });
    let resp_write = build_permission_response(&serde_json::json!(100), &perm_write);
    assert_eq!(resp_write["result"]["outcome"]["optionId"], "opt-reject");

    let perm_rg_regex = serde_json::json!({
        "toolCall": {
            "kind": "execute",
            "name": "run_command",
            "args": { "CommandLine": r#"rg -n "ГОСТ|ISO|IEEE|12207|29148" data/tickets/sections/ | head -n 20"# }
        },
        "options": [
            { "kind": "allow_once", "optionId": "allow" },
            { "kind": "reject_once", "optionId": "deny" }
        ]
    });
    let resp_rg_regex = build_permission_response(&serde_json::json!(101), &perm_rg_regex);
    assert_eq!(resp_rg_regex["result"]["outcome"]["optionId"], "allow");

    let perm_subst = serde_json::json!({
        "toolCall": {
            "kind": "execute",
            "name": "run_command",
            "args": { "CommandLine": r#"rg "$(rm -rf /)" data/tickets/"# }
        },
        "options": [
            { "kind": "allow_once", "optionId": "allow" },
            { "kind": "reject_once", "optionId": "deny" }
        ]
    });
    let resp_subst = build_permission_response(&serde_json::json!(103), &perm_subst);
    assert_eq!(resp_subst["result"]["outcome"]["optionId"], "deny");

    let perm_rm = serde_json::json!({
        "toolCall": {
            "kind": "execute",
            "name": "run_command",
            "args": { "CommandLine": "rm -rf data/tickets" }
        },
        "options": [
            { "kind": "allow_once", "optionId": "allow" },
            { "kind": "reject_once", "optionId": "deny" }
        ]
    });
    let resp_rm = build_permission_response(&serde_json::json!(102), &perm_rm);
    assert_eq!(resp_rm["result"]["outcome"]["optionId"], "deny");

    // Built-in `tutor_memory` MCP tool calls are auto-approved even if kind != read
    let perm_mcp = serde_json::json!({
        "toolCall": {
            "kind": "execute",
            "name": "mcp_tutor_memory_memory_add",
            "title": "memory_add"
        },
        "options": [
            { "kind": "allow_once", "optionId": "allow" },
            { "kind": "reject_once", "optionId": "deny" }
        ]
    });
    let resp_mcp = build_permission_response(&serde_json::json!(104), &perm_mcp);
    assert_eq!(resp_mcp["result"]["outcome"]["optionId"], "allow");

    let perm_subq = serde_json::json!({
        "toolCall": {
            "kind": "execute",
            "name": "mcp_tutor_memory_subquestion_set_familiarity",
            "title": "subquestion_set_familiarity"
        },
        "options": [
            { "kind": "allow_once", "optionId": "allow" },
            { "kind": "reject_once", "optionId": "deny" }
        ]
    });
    let resp_subq = build_permission_response(&serde_json::json!(105), &perm_subq);
    assert_eq!(resp_subq["result"]["outcome"]["optionId"], "allow");
}

#[tokio::test]
async fn test_acp_manager_mock_stdio_roundtrip() {
    let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"Mock ACP","version":"0.0.1"}}}\n'
      ;;
    *'"session/new"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"mock-sess-42"}}\n'
      ;;
    *'"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"mock-sess-42","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Ответ "}}}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"mock-sess-42","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"готов"}}}}\n'
      printf '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}\n'
      ;;
  esac
done
"#;

    let mgr = AcpManager::new(AcpConfig {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        mcp_server: None,
    });

    let status = mgr.health().await;
    assert_eq!(
        status,
        AcpStatus::Connected {
            server_name: "Mock ACP".to_string(),
            server_version: "0.0.1".to_string(),
        }
    );

    let sid = mgr.create_session().await.unwrap();
    assert_eq!(sid, "mock-sess-42");

    let mut rx = mgr.send_prompt(&sid, "Тест".to_string()).await.unwrap();
    let mut chunks = String::new();
    let mut got_done = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            StreamEvent::Chunk(c) => chunks.push_str(&c),
            StreamEvent::Done(_) => {
                got_done = true;
                break;
            }
            StreamEvent::Error(e) => panic!("unexpected ACP error: {e}"),
            _ => {}
        }
    }
    assert_eq!(chunks, "Ответ готов");
    assert!(got_done);
}

#[laravel::test(app = test_app)]
async fn test_acp_session_recovery_via_load_and_history_fallback() {
    // 1. Native `session/load` succeeds after a backend restart (session not in memory yet)
    let load_script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true},"agentInfo":{"name":"Mock ACP","version":"0.0.2"}}}\n' "$id"
      ;;
    *'"session/load"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
    *'"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"persisted-77","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Продолжили через session/load"}}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      ;;
  esac
done
"#;

    let mgr_load = Arc::new(AcpManager::new(AcpConfig {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), load_script.to_string()],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        mcp_server: None,
    }));
    let turns_load = Arc::new(TurnRegistry::default());

    let local_sess_1 = repo::create_acp_session(
        "local-load-1",
        6,
        None,
        TutorMode::Ask.as_str(),
        Some("persisted-77"),
    )
    .await
    .unwrap();

    spawn_acp_turn(
        Arc::clone(&mgr_load),
        Arc::clone(&turns_load),
        "turn-load-1".to_string(),
        local_sess_1.id.clone(),
        local_sess_1.acp_session_id.clone(),
        "пинг".to_string(),
        Vec::new(),
        Some("FALLBACK_NOT_NEEDED".to_string()),
        6,
        false,
    );

    let mut snap_ok = false;
    for _ in 0..40 {
        if let Some((snap, _)) = turns_load.snapshot("turn-load-1")
            && snap.status == TurnStatus::Done
        {
            assert_eq!(snap.raw_text, "Продолжили через session/load");
            snap_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(snap_ok, "turn-load-1 did not finish via session/load");
    assert_eq!(
        repo::get_acp_session("local-load-1")
            .await
            .unwrap()
            .unwrap()
            .acp_session_id
            .as_deref(),
        Some("persisted-77")
    );

    // 2. When `session/load` fails with Session not found, automatically recreate session and replay SQLite history
    let fallback_script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true},"agentInfo":{"name":"Mock ACP","version":"0.0.2"}}}\n' "$id"
      ;;
    *'"session/load"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"Session not found: stale-99"}}\n' "$id"
      ;;
    *'"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"recreated-100"}}\n' "$id"
      ;;
    *'"session/prompt"'*)
      case "$line" in
        *'RECOVERY_HISTORY_MARKER'*)
          printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"recreated-100","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Восстановлено с историей"}}}}\n'
          printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
          ;;
        *)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"Expected recovery prompt"}}\n' "$id"
          ;;
      esac
      ;;
  esac
done
"#;

    let mgr_fb = Arc::new(AcpManager::new(AcpConfig {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), fallback_script.to_string()],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        mcp_server: None,
    }));
    let turns_fb = Arc::new(TurnRegistry::default());

    let local_sess_2 = repo::create_acp_session(
        "local-fallback-2",
        6,
        None,
        TutorMode::Ask.as_str(),
        Some("stale-99"),
    )
    .await
    .unwrap();
    repo::append_acp_message(&local_sess_2.id, "user", "Старый вопрос про ГОСТ")
        .await
        .unwrap();
    repo::append_acp_message(&local_sess_2.id, "assistant", "Старый ответ про ГОСТ 34")
        .await
        .unwrap();
    repo::append_acp_message(&local_sess_2.id, "error", "Старая ошибка, не должна попасть")
        .await
        .unwrap();

    let all_questions = repo::list_questions_with_subs().await.unwrap();
    let q6 = all_questions.iter().find(|q| q.id == 6).unwrap();
    let prior = repo::list_acp_messages(&local_sess_2.id).await.unwrap();
    let rebuilt = build_recovery_prompt(
        q6,
        None,
        TutorMode::Ask,
        "Конспект вопроса 6",
        &all_questions,
        &[],
        &prior,
        "пинг RECOVERY_HISTORY_MARKER",
        None,
    );
    assert!(rebuilt.contains("Старый вопрос про ГОСТ"));
    assert!(rebuilt.contains("Старый ответ про ГОСТ 34"));
    assert!(!rebuilt.contains("Старая ошибка, не должна попасть"));

    spawn_acp_turn(
        Arc::clone(&mgr_fb),
        Arc::clone(&turns_fb),
        "turn-fallback-2".to_string(),
        local_sess_2.id.clone(),
        local_sess_2.acp_session_id.clone(),
        "пинг".to_string(),
        Vec::new(),
        Some(rebuilt),
        6,
        false,
    );

    let mut fb_ok = false;
    for _ in 0..40 {
        if let Some((snap, _)) = turns_fb.snapshot("turn-fallback-2")
            && snap.status == TurnStatus::Done
        {
            assert_eq!(snap.raw_text, "Восстановлено с историей");
            fb_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(fb_ok, "turn-fallback-2 did not recover via session/new");

    // SQLite external ACP session ID must now point to the newly created session
    assert_eq!(
        repo::get_acp_session("local-fallback-2")
            .await
            .unwrap()
            .unwrap()
            .acp_session_id
            .as_deref(),
        Some("recreated-100")
    );
    let msgs = repo::list_acp_messages("local-fallback-2").await.unwrap();
    assert_eq!(msgs.last().unwrap().role, "assistant");
    assert_eq!(msgs.last().unwrap().content, "Восстановлено с историей");
}

#[laravel::test(app = test_app)]
async fn test_acp_turn_cancellation_saves_partial_and_stops_immediately() {
    let slow_script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentInfo":{"name":"Mock ACP","version":"0.0.3"}}}\n' "$id"
      ;;
    *'"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"cancel-sess-1"}}\n' "$id"
      ;;
    *'"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"cancel-sess-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Частичный ответ"}}}}\n'
      ;;
    *'"session/cancel"'*)
      exit 0
      ;;
  esac
done
"#;

    let mgr = Arc::new(AcpManager::new(AcpConfig {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), slow_script.to_string()],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        mcp_server: None,
    }));
    let turns = Arc::new(TurnRegistry::default());

    let local_sess = repo::create_acp_session(
        "local-cancel-1",
        6,
        None,
        TutorMode::Ask.as_str(),
        None,
    )
    .await
    .unwrap();

    spawn_acp_turn(
        Arc::clone(&mgr),
        Arc::clone(&turns),
        "turn-cancel-1".to_string(),
        local_sess.id.clone(),
        None,
        "Расскажи длинно".to_string(),
        Vec::new(),
        None,
        6,
        false,
    );

    // Wait until partial chunk arrives
    let mut got_partial = false;
    for _ in 0..40 {
        if let Some((snap, _)) = turns.snapshot("turn-cancel-1")
            && snap.raw_text.contains("Частичный ответ")
        {
            got_partial = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(got_partial, "did not receive initial partial chunk");

    // Cancel the active turn
    if let Some(Some(acp_sid)) = turns.cancel_turn("turn-cancel-1") {
        mgr.cancel_session(&acp_sid).await;
    }

    let mut done = false;
    for _ in 0..40 {
        if let Some((snap, _)) = turns.snapshot("turn-cancel-1")
            && snap.status == TurnStatus::Done
        {
            assert!(snap.raw_text.contains("Частичный ответ"));
            assert!(snap.raw_text.contains("Генерация остановлена"));
            assert!(snap.message_id.unwrap_or(0) > 0);
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(done, "cancelled turn did not finish cleanly");

    let saved = repo::list_acp_messages("local-cancel-1").await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].role, "assistant");
    assert!(saved[0].content.contains("Частичный ответ"));
    assert!(saved[0].content.contains("Генерация остановлена"));
}

#[laravel::test(app = test_app)]
async fn test_acp_model_and_effort_catalog_and_switching() {
    // 1. Catalog parser matches real `agy acp` session/new payload and per-model effort clamping
    let sample = serde_json::json!({
        "sessionId": "probe-1",
        "models": {
            "currentModelId": "gemini-4-neon-high",
            "availableModels": [
                { "modelId": "gemini-4-neon-low", "name": "Gemini 4 Neon (Low)" },
                { "modelId": "gemini-4-neon-medium", "name": "Gemini 4 Neon (Medium)" },
                { "modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)" },
                { "modelId": "gemini-4-neon-xhigh", "name": "Gemini 4 Neon (XHigh)" },
                { "modelId": "claude-sonnet-5-5-low", "name": "Claude Sonnet 5.5 (Low)" },
                { "modelId": "claude-sonnet-5-5-medium", "name": "Claude Sonnet 5.5 (Medium)" },
                { "modelId": "claude-sonnet-5-5-high", "name": "Claude Sonnet 5.5 (High)" },
                { "modelId": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)" }
            ]
        },
        "configOptions": [
            {
                "id": "model",
                "currentValue": "gemini-4-neon",
                "options": [
                    { "value": "gemini-4-neon", "name": "Gemini 4 Neon" },
                    { "value": "claude-sonnet-5-5", "name": "Claude Sonnet 5.5" },
                    { "value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)" }
                ]
            },
            {
                "id": "thought_level",
                "currentValue": "high",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" },
                    { "value": "xhigh", "name": "Extra" }
                ]
            }
        ]
    });

    let cat = parse_config_catalog(&sample);
    assert_eq!(cat.models.len(), 3);
    assert_eq!(cat.efforts_for_model("gemini-4-neon").len(), 4);
    assert_eq!(cat.efforts_for_model("claude-sonnet-5-5").len(), 3);
    assert_eq!(cat.efforts_for_model("gemini-pro-orchestrator-neon").len(), 0);

    // Switching from xhigh -> Claude clamps effort to high; Orchestrator clears effort
    let (m_claude, e_claude) = cat.resolve_selection(Some("claude-sonnet-5-5"), Some("xhigh"));
    assert_eq!(m_claude.as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(e_claude.as_deref(), Some("high"));

    let (m_orch, e_orch) =
        cat.resolve_selection(Some("gemini-pro-orchestrator-neon"), Some("high"));
    assert_eq!(m_orch.as_deref(), Some("gemini-pro-orchestrator-neon"));
    assert_eq!(e_orch, None);

    // 2. End-to-end mock ACP server verifies session/set_config_option is applied before session/prompt
    let config_script = r#"
got_model=""
got_effort=""
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentInfo":{"name":"Mock ACP","version":"0.0.4"}}}\n' "$id"
      ;;
    *'"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"cfg-sess-1","configOptions":[{"id":"model","currentValue":"gemini-4-neon","options":[{"value":"gemini-4-neon","name":"Gemini 4 Neon"},{"value":"claude-sonnet-5-5","name":"Claude Sonnet 5.5"}]},{"id":"thought_level","currentValue":"high","options":[{"value":"low","name":"Low"},{"value":"medium","name":"Medium"},{"value":"high","name":"High"}]}]}}\n' "$id"
      ;;
    *'"session/close"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
    *'"session/set_config_option"'*)
      case "$line" in
        *'"configId":"model"'*'"value":"claude-sonnet-5-5"'*) got_model="ok" ;;
        *'"configId":"thought_level"'*'"value":"medium"'*) got_effort="ok" ;;
      esac
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
    *'"session/prompt"'*)
      if [ "$got_model" = "ok" ] && [ "$got_effort" = "ok" ]; then
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"cfg-sess-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Модель и effort применены"}}}}\n'
        printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      else
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"Missing config options"}}\n' "$id"
      fi
      ;;
  esac
done
"#;

    let mgr = Arc::new(AcpManager::new(AcpConfig {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), config_script.to_string()],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        mcp_server: None,
    }));
    let turns = Arc::new(TurnRegistry::default());

    let discovered = mgr.discover_catalog().await.unwrap();
    assert_eq!(discovered.models.len(), 2);

    repo::set_acp_model_preferences(Some("claude-sonnet-5-5"), Some("medium"))
        .await
        .unwrap();
    assert_eq!(
        repo::get_acp_model_preferences().await.unwrap(),
        (Some("claude-sonnet-5-5".to_string()), Some("medium".to_string()))
    );

    let local_sess = repo::create_acp_session(
        "local-cfg-1",
        6,
        None,
        TutorMode::Ask.as_str(),
        None,
    )
    .await
    .unwrap();

    spawn_acp_turn(
        Arc::clone(&mgr),
        Arc::clone(&turns),
        "turn-cfg-1".to_string(),
        local_sess.id.clone(),
        None,
        "Тест выбора модели".to_string(),
        Vec::new(),
        None,
        6,
        false,
    );

    let mut done = false;
    for _ in 0..40 {
        if let Some((snap, _)) = turns.snapshot("turn-cfg-1")
            && snap.status == TurnStatus::Done
        {
            assert_eq!(snap.raw_text, "Модель и effort применены");
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(done, "turn-cfg-1 did not apply model and effort before prompt");
}

#[test]
fn test_ask_prompt_and_quote_roundtrip() {
    let encoded = encode_user_message_with_quote(Some("Цитата из билета"), "Что это значит?");
    let (quote, body) = decode_user_message_with_quote(&encoded);
    assert_eq!(quote.as_deref(), Some("Цитата из билета"));
    assert_eq!(body, "Что это значит?");

    let (no_quote, plain) = decode_user_message_with_quote("Обычный вопрос");
    assert_eq!(no_quote, None);
    assert_eq!(plain, "Обычный вопрос");

    let encoded_ref =
        encode_user_message_with_quote_ref(Some("Ответ ИИ про ГОСТ"), Some(42), "Уточни деталь");
    let meta = decode_user_message_meta(&encoded_ref);
    assert_eq!(meta.quote.as_deref(), Some("Ответ ИИ про ГОСТ"));
    assert_eq!(meta.quote_msg_id, Some(42));
    assert_eq!(meta.body, "Уточни деталь");

    // Inline multi-quote parsing, rendering, XSS escaping, and prompt cleanup
    let multi = "Сначала текст\n> [ai#10] Первая цитата\n> продолжение первой\nПотом ещё текст\n> [ai#12] Вторая цитата <script>x</script>\n> [ai#15] Третья вплотную\n> Обычная цитата\nФинал";
    let blocks = parse_user_message_blocks(multi);
    assert_eq!(
        blocks,
        vec![
            UserMessageBlock::Text("Сначала текст".to_string()),
            UserMessageBlock::Quote {
                text: "Первая цитата\nпродолжение первой".to_string(),
                msg_id: Some(10),
            },
            UserMessageBlock::Text("Потом ещё текст".to_string()),
            UserMessageBlock::Quote {
                text: "Вторая цитата <script>x</script>".to_string(),
                msg_id: Some(12),
            },
            UserMessageBlock::Quote {
                text: "Третья вплотную\nОбычная цитата".to_string(),
                msg_id: Some(15),
            },
            UserMessageBlock::Text("Финал".to_string()),
        ]
    );

    let rendered = render_user_message_html(multi);
    assert!(rendered.contains(r#"onclick="jumpToAiMessage(10)""#));
    assert!(rendered.contains(r#"onclick="jumpToAiMessage(12)""#));
    assert!(rendered.contains(r#"onclick="jumpToAiMessage(15)""#));
    assert!(!rendered.contains("[ai#10]"));
    assert!(!rendered.contains("<script>"));
    assert!(rendered.contains("&lt;script&gt;"));

    let cleaned = clean_user_message_for_prompt(multi);
    assert!(!cleaned.contains("[ai#10]"));
    assert!(cleaned.contains("> Первая цитата"));
    assert!(cleaned.contains("> Вторая цитата"));
}

#[laravel::test(app = test_app)]
async fn test_ask_prompt_embeds_quote_and_ticket_notes() {
    let all_questions = repo::list_questions_with_subs().await.unwrap();
    let q1 = all_questions.iter().find(|q| q.id == 1).unwrap();
    let (display, prompt) = build_ask_prompt(
        q1,
        "Почему так?",
        Some("Коробочное ПО — типовое решение"),
        "Конспект билета 1",
        &all_questions,
        &[],
    );
    let (decoded_q, decoded_body) = decode_user_message_with_quote(&display);
    assert_eq!(decoded_q.as_deref(), Some("Коробочное ПО — типовое решение"));
    assert_eq!(decoded_body, "Почему так?");
    assert!(prompt.contains("Выделенный студентом фрагмент конспекта"));
    assert!(prompt.contains("Коробочное ПО — типовое решение"));
    assert!(prompt.contains("Конспект билета 1"));
    assert!(prompt.contains("Карта всех 40 вопросов"));
    assert!(prompt.contains("Долговременная память о студенте"));
    assert!(prompt.contains("memory_add"));
    assert!(prompt.contains("data/tickets/sections/09.typ"));
    assert!(prompt.contains("Почему так?"));
}

#[laravel::test(app = test_app)]
async fn test_mcp_memory_server_and_memory_ui(app: Application) {
    use sgu_papshev_exam_harness::http::handlers::mcp::McpAuthToken;

    // Fresh DB must start with empty tutor_memories (no personal data baked into repo)
    assert!(repo::list_all_tutor_memories().await.unwrap().is_empty());

    // Unauthorized MCP request is rejected with 401
    app.post("/api/mcp/memory")
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        }))
        .await
        .assert_status(401);

    let token = app.resolve::<McpAuthToken>().await.0.clone();
    let auth = format!("Bearer {token}");

    // MCP initialize & tools/list
    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-11-25" }
        }))
        .await
        .assert_ok()
        .assert_json_path("result.serverInfo.name", "tutor_memory");

    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .await
        .assert_ok()
        .assert_see("memory_add")
        .assert_see("memory_update")
        .assert_see("memory_delete")
        .assert_see("memory_list")
        .assert_see("subquestion_list")
        .assert_see("subquestion_set_familiarity");

    // Validation error when question_id missing for scope='question'
    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "memory_add",
                "arguments": {
                    "scope": "question",
                    "category": "mnemonic",
                    "content": "Каркас 3+3+3"
                }
            }
        }))
        .await
        .assert_ok()
        .assert_json_path("result.isError", true);

    // Valid memory_add via MCP
    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "memory_add",
                "arguments": {
                    "scope": "question",
                    "question_id": 7,
                    "category": "mnemonic",
                    "content": "Каркас 3+3+3 для 9 разделов ГОСТ 34.602-89"
                }
            }
        }))
        .await
        .assert_ok()
        .assert_json_path("result.isError", false)
        .assert_see("Каркас 3+3+3");

    let memories = repo::list_relevant_memories_for_question(7).await.unwrap();
    assert_eq!(memories.len(), 1);
    let mem_id = memories[0].id;

    // Prompt for Q7 embeds the stored memory with its #id
    let all_questions = repo::list_questions_with_subs().await.unwrap();
    let q7 = all_questions.iter().find(|q| q.id == 7).unwrap();
    let (_, prompt_q7) = build_ask_prompt(q7, "Проверь меня", None, "Конспект 7", &all_questions, &memories);
    assert!(prompt_q7.contains(&format!("[#{mem_id} | вопрос №7 | mnemonic]")));
    assert!(prompt_q7.contains("Каркас 3+3+3"));

    // Update memory via MCP
    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "memory_update",
                "arguments": {
                    "id": mem_id,
                    "content": "Обновлённый каркас 3+3+3: В общем, цели, что автоматизируем"
                }
            }
        }))
        .await
        .assert_ok()
        .assert_json_path("result.isError", false);

    // Memory UI page renders the saved memory
    app.get("/memory")
        .await
        .assert_ok()
        .assert_see("Память ИИ-тьютора")
        .assert_see("Обновлённый каркас 3+3+3: В общем, цели, что автоматизируем")
        .assert_see("Вопрос №7");

    // Delete memory via MCP
    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "memory_delete",
                "arguments": { "id": mem_id }
            }
        }))
        .await
        .assert_ok()
        .assert_json_path("result.isError", false);

    assert!(repo::list_all_tutor_memories().await.unwrap().is_empty());

    // MCP subquestion_list & subquestion_set_familiarity
    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "subquestion_list",
                "arguments": { "question_id": 7 }
            }
        }))
        .await
        .assert_ok()
        .assert_json_path("result.isError", false)
        .assert_see("Что техническое задание фиксирует");

    // Reject out-of-range level
    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "subquestion_set_familiarity",
                "arguments": { "subquestion_id": "7.2", "level": 5 }
            }
        }))
        .await
        .assert_ok()
        .assert_json_path("result.isError", true);

    // Update subquestion 7.2 -> level 2 via MCP
    app.post("/api/mcp/memory")
        .header("authorization", &auth)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "subquestion_set_familiarity",
                "arguments": {
                    "subquestion_id": "7.2",
                    "level": 2,
                    "reason": "Уверенно назвал оба пункта"
                }
            }
        }))
        .await
        .assert_ok()
        .assert_json_path("result.isError", false)
        .assert_see("глубоко");

    let q7_after = repo::get_question_with_subs(7).await.unwrap().unwrap();
    let sub72 = q7_after.subquestions.iter().find(|s| s.id == "7.2").unwrap();
    assert_eq!(sub72.familiarity, 2);

    // Live UI progress-sync endpoint returns OOB updates reflecting level 2
    app.get("/questions/7/progress-sync")
        .await
        .assert_ok()
        .assert_see_html(r#"id="subq-7-2""#)
        .assert_see_html(r#"hx-swap-oob="outerHTML""#)
        .assert_see("(65/168)")
        .assert_see("(36/168)");
}

#[laravel::test(app = test_app)]
async fn test_http_routes_and_htmx_familiarity_update(app: Application) {
    app.get("/")
        .await
        .assert_ok()
        .assert_see("Покрытие экзамена")
        .assert_see("Общая двойная полоска")
        .assert_see("По типам вопросов")
        .assert_see("Анти-выгорание очередь");

    app.get("/questions")
        .await
        .assert_ok()
        .assert_see("Каталог всех 40 вопросов")
        .assert_see("Найдено вопросов:");

    // HTMX partial filtering returns fragment without full HTML wrapper
    app.get("/questions?question_type=%D1%82%D0%B5%D1%80%D0%BC%D0%B8%D0%BD%D1%8B")
        .header("hx-request", "true")
        .await
        .assert_ok()
        .assert_see("Понятие информационной системы")
        .assert_dont_see("<!DOCTYPE html>");

    app.get("/questions/1")
        .await
        .assert_ok()
        .assert_see("Понятие информационной системы")
        .assert_see("Коробочное ПО")
        .assert_dont_see("Диаграмма состояний")
        .assert_see("AI-тренажёр")
        .assert_see_html(r#"id="ticket-notes-body""#)
        .assert_see_html(r#"id="notes-selection-fab""#)
        .assert_see_html(r#"id="notes-ask-popover""#)
        .assert_see_html(r#"id="ai-expand-btn""#)
        .assert_see_html(r#"id="ai-model-config""#)
        .assert_see_html(r#"hx-get="/acp/config""#)
        .assert_see_html(r#"id="subq-1-1""#)
        .assert_see_html(r##"hx-target="#subq-1-1""##)
        .assert_dont_see_html(r##"hx-target="#subq-1.1""##)
        .assert_see("Спросить агента");

    // Ask-by-quote endpoint creates an `ask` session, renders quote + question, and attaches SSE stream
    app.post("/questions/1/ai/ask")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("quote", "Файл-серверные — программные компоненты взаимодействуют с данными"),
            ("message", "В чём главное отличие от клиент-серверных?"),
        ])
        .await
        .assert_ok()
        .assert_see("Файл-серверные — программные компоненты взаимодействуют с данными")
        .assert_see("В чём главное отличие от клиент-серверных?")
        .assert_see_html("data-acp-stream-url=");

    let sessions = repo::list_acp_sessions_for_question(1).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].mode, TutorMode::Ask.as_str());

    // Append an assistant markdown message and verify Copy MD, Quote button, and anchor ID render
    let sid = sessions[0].id.clone();
    let ai_msg = repo::append_acp_message(&sid, "assistant", "## Заголовок\n- Пункт **1**")
        .await
        .unwrap();
    app.get(&format!("/questions/1/ai/session/{sid}"))
        .await
        .assert_ok()
        .assert_see("Копировать MD")
        .assert_see("Цитировать")
        .assert_see_html(&format!(r#"id="ai-msg-{}""#, ai_msg.id))
        .assert_see_html("<textarea data-md-source hidden>## Заголовок\n- Пункт **1**</textarea>");

    // Send a follow-up with multiple inline quotes interleaved with text and verify both clickable jump buttons render
    let ai_msg_2 = repo::append_acp_message(&sid, "assistant", "Второй ответ ИИ про серверы")
        .await
        .unwrap();
    let multi_quote_body = format!(
        "Смотри, тут было:\n> [ai#{}] Пункт 1\nА потом ты добавил:\n> [ai#{}] Второй ответ ИИ про серверы\nРаскрой пункт 1 подробнее",
        ai_msg.id, ai_msg_2.id
    );
    app.post(&format!("/ai/sessions/{sid}/messages"))
        .header("sec-fetch-site", "same-origin")
        .form(&[("message", multi_quote_body.as_str())])
        .await
        .assert_ok()
        .assert_see("Смотри, тут было:")
        .assert_see("Пункт 1")
        .assert_see("Второй ответ ИИ про серверы")
        .assert_see("Раскрой пункт 1 подробнее")
        .assert_see_html(r#"<span class="block italic line-clamp-4 whitespace-pre-wrap opacity-95">Пункт 1</span>"#)
        .assert_see_html(&format!(r#"onclick="jumpToAiMessage({})""#, ai_msg.id))
        .assert_see_html(&format!(r#"onclick="jumpToAiMessage({})""#, ai_msg_2.id));

    // Clear the active session: UI resets to clean chat, but the old chat is preserved in SQLite and shown in the chats list
    app.post(&format!("/questions/1/ai/session/{sid}/clear"))
        .header("sec-fetch-site", "same-origin")
        .await
        .assert_ok()
        .assert_see("Спросить агента")
        .assert_see("Чаты (1)")
        .assert_see_html(r#"id="ai-sessions-drawer""#)
        .assert_see("В чём главное отличие от клиент-серверных?");

    assert_eq!(repo::list_acp_sessions_for_question(1).await.unwrap().len(), 1);
    assert!(!repo::list_acp_messages(&sid).await.unwrap().is_empty());

    // Reopen the preserved chat from the history list and verify the clickable quote jump still renders
    app.get(&format!("/questions/1/ai/session/{sid}"))
        .await
        .assert_ok()
        .assert_see("Раскрой пункт 1 подробнее")
        .assert_see("Редактировать")
        .assert_see_html(r#"id="ai-reply-input""#)
        .assert_see_html("data-chat-textarea")
        .assert_see_html(&format!(r#"onclick="jumpToAiMessage({})""#, ai_msg.id));

    // Edit the first user message: old AI reply and later messages are truncated and a fresh turn starts
    let first_user_msg = repo::list_acp_messages(&sid)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.role == "user")
        .unwrap();
    app.post(&format!("/ai/sessions/{sid}/messages/{}/edit", first_user_msg.id))
        .header("sec-fetch-site", "same-origin")
        .form(&[("message", "Обновлённый вопрос про клиент-сервер")])
        .await
        .assert_ok()
        .assert_see("Обновлённый вопрос про клиент-сервер")
        .assert_see("Файл-серверные — программные компоненты взаимодействуют с данными")
        .assert_see("■ Стоп")
        .assert_see_html("data-acp-stream-url=")
        .assert_dont_see("Раскрой пункт 1 подробнее");

    // Cancel endpoint responds cleanly
    app.post("/ai/turns/nonexistent-turn/cancel")
        .header("sec-fetch-site", "same-origin")
        .await
        .assert_ok()
        .assert_json_path("ok", true);

    // Start mode endpoint (4 mode buttons) renders cleanly with summaries
    app.post("/questions/1/ai/start")
        .header("sec-fetch-site", "same-origin")
        .form(&[("mode", "explain_surface"), ("subquestion_id", "")])
        .await
        .assert_ok()
        .assert_see("Чаты (2)")
        .assert_see("■ Стоп");

    // Explicitly deleting from the chat list permanently removes the edited session
    app.post(&format!("/questions/1/ai/session/{sid}/delete"))
        .header("sec-fetch-site", "same-origin")
        .await
        .assert_ok()
        .assert_see("Спросить агента")
        .assert_dont_see("Обновлённый вопрос про клиент-сервер");

    assert!(repo::list_acp_messages(&sid).await.unwrap().is_empty());

    app.get("/tickets")
        .await
        .assert_ok()
        .assert_see("Билет №1")
        .assert_see("Билет №22");

    app.get("/tickets/random")
        .await
        .assert_ok()
        .assert_see("Билет №");

    app.get("/ticket-images/1-1.png").await.assert_ok();
    app.get("/ticket-images/..%2Fmain.typ")
        .await
        .assert_status(404);

    app.get("/export/familiarity.json")
        .await
        .assert_ok()
        .assert_json_path("coverage.total_subquestions", 168)
        .assert_json_path("coverage.surf", 64)
        .assert_json_path("coverage.deep", 35);

    // Subquestion familiarity update (1.1 was 0 -> set to 2) updates DB and returns OOB coverage
    app.post("/subquestions/1.1/familiarity")
        .header("sec-fetch-site", "same-origin")
        .form(&[("level", "2"), ("context", "question"), ("phase", "auto")])
        .await
        .assert_ok()
        .assert_see_html(r#"hx-swap-oob="true""#)
        .assert_see("(65/168)")
        .assert_see("(36/168)");

    let q1 = repo::get_question_with_subs(1).await.unwrap().unwrap();
    assert_eq!(q1.subquestions[0].familiarity, 2);
}

#[laravel::test(app = test_app)]
async fn test_ai_photo_upload_acp_prompt_serving_and_cleanup(app: Application) {
    use base64::Engine as _;
    use laravel::http::client::Attachment;

    // 1x1 valid PNG bytes
    const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let png_bytes = base64::engine::general_purpose::STANDARD
        .decode(TINY_PNG_B64)
        .unwrap();

    // 1. ACP protocol request includes image block before text block
    let prompt_req = build_session_prompt_request_with_images(
        7,
        "sess-img-1",
        "Что на схеме?",
        &[PromptImage {
            mime_type: "image/png".to_string(),
            data_base64: TINY_PNG_B64.to_string(),
        }],
    );
    let blocks = prompt_req["params"]["prompt"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "image");
    assert_eq!(blocks[0]["mimeType"], "image/png");
    assert_eq!(blocks[0]["data"], TINY_PNG_B64);
    assert_eq!(blocks[1]["type"], "text");
    assert_eq!(blocks[1]["text"], "Что на схеме?");

    // 2. End-to-end mock ACP server verifies base64 image block arrives in session/prompt
    let img_script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"promptCapabilities":{"image":true}},"agentInfo":{"name":"Mock ACP","version":"0.0.5"}}}\n' "$id"
      ;;
    *'"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"img-sess-1"}}\n' "$id"
      ;;
    *'"session/prompt"'*)
      if printf '%s' "$line" | grep -q '"type":"image"' && printf '%s' "$line" | grep -q '"mimeType":"image/png"' && printf '%s' "$line" | grep -q 'iVBORw0KGgo'; then
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"img-sess-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Вижу PNG-изображение!"}}}}\n'
        printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      else
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"Image block missing"}}\n' "$id"
      fi
      ;;
  esac
done
"#;
    let mgr = Arc::new(AcpManager::new(AcpConfig {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), img_script.to_string()],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        mcp_server: None,
    }));
    let turns = Arc::new(TurnRegistry::default());
    let local_img_sess = repo::create_acp_session(
        "local-img-1",
        6,
        None,
        TutorMode::Ask.as_str(),
        None,
    )
    .await
    .unwrap();

    spawn_acp_turn(
        Arc::clone(&mgr),
        Arc::clone(&turns),
        "turn-img-1".to_string(),
        local_img_sess.id.clone(),
        None,
        "Проверь картинку".to_string(),
        vec![PromptImage {
            mime_type: "image/png".to_string(),
            data_base64: TINY_PNG_B64.to_string(),
        }],
        None,
        6,
        false,
    );

    let mut last_snap = None;
    let mut img_turn_ok = false;
    for _ in 0..40 {
        if let Some((snap, _)) = turns.snapshot("turn-img-1") {
            if snap.status == TurnStatus::Done {
                assert_eq!(snap.raw_text, "Вижу PNG-изображение!");
                img_turn_ok = true;
                break;
            }
            last_snap = Some(snap);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        img_turn_ok,
        "turn-img-1 did not receive image content block; last_snap={last_snap:?}"
    );

    // 3. HTTP multipart upload (photo-only without caption) on /questions/1/ai/ask
    app.post("/questions/1/ai/ask")
        .header("sec-fetch-site", "same-origin")
        .attach(
            "images[]",
            Attachment::from_data(png_bytes.clone(), "diagram.png").mime("image/png"),
        )
        .await
        .assert_ok()
        .assert_see_html("/ai/uploads/")
        .assert_see_html("diagram.png");

    let sessions = repo::list_acp_sessions_for_question(1).await.unwrap();
    assert_eq!(sessions.len(), 1);
    let sid = sessions[0].id.clone();

    let atts_map = repo::list_acp_attachments_for_session(&sid).await.unwrap();
    let first_atts: Vec<_> = atts_map.values().flatten().collect();
    assert_eq!(first_atts.len(), 1);
    let first_filename = first_atts[0].filename.clone();
    assert!(first_filename.ends_with(".png"));

    // Chat history summary shows photo marker when text is empty
    let summaries = repo::list_acp_session_summaries_for_question(1).await.unwrap();
    assert_eq!(summaries[0].preview, "📷 Фото");

    // Uploaded image is served cleanly and path traversal is rejected
    let served = app.get(&format!("/ai/uploads/{first_filename}")).await;
    served.assert_ok();
    assert_eq!(served.header("content-type"), Some("image/png"));
    let disk_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("storage/app/ai_uploads")
        .join(&first_filename);
    assert_eq!(std::fs::read(&disk_path).unwrap(), png_bytes);

    app.get("/ai/uploads/..%2Fexam_harness.sqlite")
        .await
        .assert_status(404);

    // 4. Follow-up message with photo + caption on /ai/sessions/{sid}/messages
    app.post(&format!("/ai/sessions/{sid}/messages"))
        .header("sec-fetch-site", "same-origin")
        .attach(
            "images[]",
            Attachment::from_data(png_bytes.clone(), "notes.png").mime("image/png"),
        )
        .form(&[("message", "Проверь эту схему")])
        .await
        .assert_ok()
        .assert_see("Проверь эту схему")
        .assert_see_html("/ai/uploads/")
        .assert_see_html("notes.png");

    // 5. Reject non-image uploads with 422
    app.post(&format!("/ai/sessions/{sid}/messages"))
        .header("sec-fetch-site", "same-origin")
        .attach(
            "images[]",
            Attachment::from_data(b"not an image".to_vec(), "evil.txt").mime("text/plain"),
        )
        .form(&[("message", "Посмотри")])
        .await
        .assert_status(422);

    // 6. Deleting the session cleans up DB attachments AND files on disk
    let all_files = repo::list_acp_attachment_filenames_for_session(&sid)
        .await
        .unwrap();
    assert_eq!(all_files.len(), 2);

    app.post(&format!("/questions/1/ai/session/{sid}/delete"))
        .header("sec-fetch-site", "same-origin")
        .await
        .assert_ok();

    assert!(
        repo::list_acp_attachments_for_session(&sid)
            .await
            .unwrap()
            .is_empty()
    );
    for fname in all_files {
        app.get(&format!("/ai/uploads/{fname}"))
            .await
            .assert_status(404);
    }
}

#[laravel::test(app = test_app)]
async fn test_global_chat_tab_sessions_prompts_and_progress_sync(app: Application) {
    use base64::Engine as _;
    use laravel::http::client::Attachment;

    const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let png_bytes = base64::engine::general_purpose::STANDARD
        .decode(TINY_PNG_B64)
        .unwrap();

    // 1. Global prompt includes full 40-question catalog with subquestion familiarity and all memories
    let mem = repo::create_tutor_memory(
        "global",
        None,
        "bridge",
        "Стандарты ГОСТ 34 и ГОСТ 19 учить вместе",
    )
    .await
    .unwrap();
    let all_questions = repo::list_questions_with_subs().await.unwrap();
    let all_memories = repo::list_all_tutor_memories().await.unwrap();

    let global_prompt =
        build_global_initial_prompt("Давай выучим все стандарты разом", &all_questions, &all_memories);
    assert!(global_prompt.contains("Глобального чата по всему курсу"));
    assert!(global_prompt.contains("Полный каталог курса (40 вопросов, 22 билета"));
    assert!(global_prompt.contains("6.3"));
    assert!(global_prompt.contains("7.4"));
    assert!(global_prompt.contains("subquestion_set_familiarity"));
    assert!(global_prompt.contains(&format!("[#{} | global | bridge]", mem.id)));
    assert!(global_prompt.contains("Давай выучим все стандарты разом"));

    // 2. Navigation tab and /chat page render cleanly with quick-start cluster cards
    app.get("/")
        .await
        .assert_ok()
        .assert_see_html(r#"href="/chat""#);

    app.get("/chat")
        .await
        .assert_ok()
        .assert_see("Глобальный чат")
        .assert_see("Все стандарты разом")
        .assert_see("Сравнение паттернов")
        .assert_see("Все диаграммы и нотации")
        .assert_see("Сквозной квиз по пробелам")
        .assert_see_html(r#"data-global-chat="1""#)
        .assert_see_html(r#"id="global-chat-progress""#);

    // 3. Starting a global chat with text + photo creates question_id=0 session and pushes URL
    let started = app
        .post("/chat/start")
        .header("sec-fetch-site", "same-origin")
        .attach(
            "images[]",
            Attachment::from_data(png_bytes.clone(), "standards.png").mime("image/png"),
        )
        .form(&[("message", "Разберём все стандарты из билетов 6 и 7")])
        .await;
    started
        .assert_ok()
        .assert_see("Разберём все стандарты из билетов 6 и 7")
        .assert_see_html("/ai/uploads/")
        .assert_see_html("standards.png")
        .assert_see_html("data-acp-stream-url=");

    let global_sessions = repo::list_global_acp_sessions().await.unwrap();
    assert_eq!(global_sessions.len(), 1);
    let sid = global_sessions[0].id.clone();
    assert_eq!(global_sessions[0].question_id, GLOBAL_CHAT_QUESTION_ID);
    assert_eq!(global_sessions[0].mode, TutorMode::Global.as_str());
    assert_eq!(
        started.header("hx-push-url"),
        Some(format!("/chat?session={sid}").as_str())
    );

    // Global sessions must not leak into question-specific sessions and cannot be loaded under /questions/{id}
    assert!(repo::list_acp_sessions_for_question(6).await.unwrap().is_empty());
    app.get(&format!("/questions/6/ai/session/{sid}"))
        .await
        .assert_status(404);

    // 4. Follow-up message on global session works via /ai/sessions/{sid}/messages
    let ai_reply = repo::append_acp_message(&sid, "assistant", "Сводка по ГОСТ 34 и ГОСТ 19")
        .await
        .unwrap();
    app.post(&format!("/ai/sessions/{sid}/messages"))
        .header("sec-fetch-site", "same-origin")
        .form(&[(
            "message",
            format!("> [ai#{}] Сводка по ГОСТ 34\nСравни 34.601 и 34.602", ai_reply.id).as_str(),
        )])
        .await
        .assert_ok()
        .assert_see("Сравни 34.601 и 34.602")
        .assert_see_html(&format!(r#"onclick="jumpToAiMessage({})""#, ai_reply.id));

    // Verify recovery prompt preserves global history
    let history = repo::list_acp_messages(&sid).await.unwrap();
    let recovery = build_global_recovery_prompt(
        &all_questions,
        &all_memories,
        &history,
        "А теперь проверь меня",
        None,
    );
    assert!(recovery.contains("Сводка по ГОСТ 34 и ГОСТ 19"));
    assert!(recovery.contains("А теперь проверь меня"));

    // 5. Editing the first user message in global chat truncates subsequent turns and renders global panel
    let first_user = history.iter().find(|m| m.role == "user").unwrap();
    app.post(&format!("/ai/sessions/{sid}/messages/{}/edit", first_user.id))
        .header("sec-fetch-site", "same-origin")
        .form(&[("message", "Обновлённый запрос по всем стандартам")])
        .await
        .assert_ok()
        .assert_see("Обновлённый запрос по всем стандартам")
        .assert_see_html(r#"data-global-chat="1""#)
        .assert_dont_see("Сравни 34.601 и 34.602");

    // 6. Switching to /chat/new preserves the existing session in sidebar, and /chat/session/{sid} reloads it
    app.get("/chat/new")
        .await
        .assert_ok()
        .assert_see("Все стандарты разом")
        .assert_see("Обновлённый запрос по всем стандартам");

    app.get(&format!("/chat/session/{sid}"))
        .await
        .assert_ok()
        .assert_see("Обновлённый запрос по всем стандартам")
        .assert_see_html(r#"id="ai-reply-form""#);

    // 7. Live progress-sync reflects cross-question familiarity updates (e.g., from MCP)
    repo::update_subquestion_familiarity("6.3", 2).await.unwrap();
    repo::update_subquestion_familiarity("7.4", 2).await.unwrap();
    app.get("/chat/progress-sync")
        .await
        .assert_ok()
        .assert_see_html(r#"id="global-chat-progress""#)
        .assert_see_html(r#"hx-swap-oob="true""#)
        .assert_see("Формальные стандарты")
        .assert_see_html("66 из 168")
        .assert_see_html("37 из 168");

    // 8. Deleting the global session cleans up DB rows and uploaded files on disk
    let uploaded_files = repo::list_acp_attachment_filenames_for_session(&sid)
        .await
        .unwrap();
    assert_eq!(uploaded_files.len(), 1);

    app.post(&format!("/chat/session/{sid}/delete"))
        .header("sec-fetch-site", "same-origin")
        .await
        .assert_ok()
        .assert_see("Все стандарты разом")
        .assert_dont_see("Обновлённый запрос по всем стандартам");

    assert!(repo::list_global_acp_sessions().await.unwrap().is_empty());
    for fname in uploaded_files {
        app.get(&format!("/ai/uploads/{fname}"))
            .await
            .assert_status(404);
    }
}
