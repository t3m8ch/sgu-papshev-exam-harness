use std::path::PathBuf;

use chrono::Utc;
use laravel::Application;
use laravel::testing::prelude::*;
use serde_json::Value;

use sgu_papshev_exam_harness::acp::client::{AcpConfig, AcpManager};
use sgu_papshev_exam_harness::acp::prompts::{
    TutorMode, build_ask_prompt, decode_user_message_with_quote, encode_user_message_with_quote,
};
use sgu_papshev_exam_harness::acp::protocol::{
    AcpStatus, StreamEvent, build_permission_response, parse_session_update,
};
use sgu_papshev_exam_harness::db::{repo, seeder};
use sgu_papshev_exam_harness::domain::coverage::{StudyPhase, compute_coverage};
use sgu_papshev_exam_harness::domain::scheduler::{PaceRole, PhaseMode, build_schedule};
use sgu_papshev_exam_harness::domain::tickets::build_tickets;
use sgu_papshev_exam_harness::domain::typst_render::{
    render_question_notes, render_typst_to_html,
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
    assert_eq!(total_subs, 165);

    let cov = compute_coverage(&questions);
    assert_eq!(cov.overall.total, 165);
    assert_eq!(cov.overall.surf_count, 64);
    assert_eq!(cov.overall.deep_count, 35);
    assert_eq!(cov.overall.surf_pct, 39);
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

    let html_01 = render_question_notes(&["data/tickets/sections/01.typ".to_string()], &base);
    assert!(html_01.contains("<h3>Понятие информационной системы"));
    assert!(html_01.contains(r#"src="/ticket-images/1-1.png""#));
    assert!(html_01.contains("<u>состояниях</u>"));

    // #include expansion for question 17 (includes use-case-diagram.typ)
    let html_17 = render_question_notes(&["data/tickets/sections/17.typ".to_string()], &base);
    assert!(html_17.contains("Диаграмма прецедентов"));
    assert!(html_17.contains(r#"src="/ticket-images/17-use-case-example.png""#));

    // Typst definition list (`/ Term: description`) and fenced Python code block from 15.typ
    let html_15 = render_question_notes(&["data/tickets/sections/15.typ".to_string()], &base);
    assert!(html_15.contains(r#"<div class="typst-def"><strong>Структурные диаграммы</strong> — "#));
    assert!(!html_15.contains("/ Структурные диаграммы:"));
    assert!(html_15.contains(r#"<pre class="typst-code"><code class="language-python">"#));
    assert!(html_15.contains("class VideoFile:\n    def __init__(self, filename):"));
    assert!(!html_15.contains("```python"));

    // XSS escaping check
    let unsafe_html = render_typst_to_html("== <script>alert(1)</script>\n\nТекст *жирный* `code`");
    assert!(!unsafe_html.contains("<script>"));
    assert!(unsafe_html.contains("&lt;script&gt;"));
    assert!(unsafe_html.contains("<strong>жирный</strong>"));
    assert!(unsafe_html.contains("<code>code</code>"));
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

#[test]
fn test_ask_prompt_and_quote_roundtrip() {
    let encoded = encode_user_message_with_quote(Some("Цитата из билета"), "Что это значит?");
    let (quote, body) = decode_user_message_with_quote(&encoded);
    assert_eq!(quote.as_deref(), Some("Цитата из билета"));
    assert_eq!(body, "Что это значит?");

    let (no_quote, plain) = decode_user_message_with_quote("Обычный вопрос");
    assert_eq!(no_quote, None);
    assert_eq!(plain, "Обычный вопрос");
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
    );
    let (decoded_q, decoded_body) = decode_user_message_with_quote(&display);
    assert_eq!(decoded_q.as_deref(), Some("Коробочное ПО — типовое решение"));
    assert_eq!(decoded_body, "Почему так?");
    assert!(prompt.contains("Выделенный студентом фрагмент конспекта"));
    assert!(prompt.contains("Коробочное ПО — типовое решение"));
    assert!(prompt.contains("Конспект билета 1"));
    assert!(prompt.contains("Карта всех 40 вопросов"));
    assert!(prompt.contains("data/tickets/sections/09.typ"));
    assert!(prompt.contains("Почему так?"));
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
        .assert_see("/ticket-images/1-1.png")
        .assert_see("AI-тренажёр")
        .assert_see_html(r#"id="ticket-notes-body""#)
        .assert_see_html(r#"id="notes-selection-fab""#)
        .assert_see_html(r#"id="notes-ask-popover""#)
        .assert_see_html(r#"id="ai-expand-btn""#)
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

    // Append an assistant markdown message and verify the Copy MD button & raw markdown source render
    let sid = sessions[0].id.clone();
    repo::append_acp_message(&sid, "assistant", "## Заголовок\n- Пункт **1**")
        .await
        .unwrap();
    app.get(&format!("/questions/1/ai/session/{sid}"))
        .await
        .assert_ok()
        .assert_see("Копировать MD")
        .assert_see_html("<textarea data-md-source hidden>## Заголовок\n- Пункт **1**</textarea>");

    // Clear the active session and verify clean empty AI panel + empty DB tables for it
    app.post(&format!("/questions/1/ai/session/{sid}/clear"))
        .header("sec-fetch-site", "same-origin")
        .await
        .assert_ok()
        .assert_see("Спросить агента")
        .assert_dont_see("В чём главное отличие от клиент-серверных?");

    assert!(repo::list_acp_sessions_for_question(1).await.unwrap().is_empty());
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
        .assert_json_path("coverage.total_subquestions", 165)
        .assert_json_path("coverage.surf", 64)
        .assert_json_path("coverage.deep", 35);

    // Subquestion familiarity update (1.1 was 0 -> set to 2) updates DB and returns OOB coverage
    app.post("/subquestions/1.1/familiarity")
        .header("sec-fetch-site", "same-origin")
        .form(&[("level", "2"), ("context", "question"), ("phase", "auto")])
        .await
        .assert_ok()
        .assert_see_html(r#"hx-swap-oob="true""#)
        .assert_see("(65/165)")
        .assert_see("(36/165)");

    let q1 = repo::get_question_with_subs(1).await.unwrap().unwrap();
    assert_eq!(q1.subquestions[0].familiarity, 2);
}
