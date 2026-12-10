use laravel::prelude::*;

use crate::http::handlers::{ai, dashboard, memory, questions, settings, tickets};

pub fn routes(route: &mut Router) {
    // Dashboard & smart queue
    route.get("/", dashboard::index);
    route.get("/partials/queue", dashboard::queue_partial);
    route.post("/queue/skip/{id}", dashboard::skip_question);

    // Catalog, study workspace, familiarity tracking, and ticket images
    route.get("/questions", questions::index);
    route.get("/questions/{id}", questions::show);
    route.get("/questions/{id}/progress-sync", questions::progress_sync);
    route.post("/subquestions/{id}/familiarity", questions::update_familiarity);
    route.get("/ticket-images/{filename}", questions::ticket_image);

    // 22 Exam tickets & random ticket picker
    route.get("/tickets", tickets::index);
    route.get("/tickets/random", tickets::random_ticket);

    // Global cross-course AI chat
    route.get("/chat", ai::global_chat_index);
    route.get("/chat/new", ai::global_chat_new);
    route.get("/chat/session/{session_id}", ai::global_chat_load);
    route.post("/chat/start", ai::global_chat_start);
    route.post("/chat/session/{session_id}/delete", ai::global_chat_delete);
    route.get("/chat/progress-sync", ai::global_chat_progress_sync);

    // Persistent tutor memory management
    route.get("/memory", memory::index);
    route.post("/memory", memory::store);
    route.post("/memory/{id}/update", memory::update);
    route.post("/memory/{id}/delete", memory::destroy);

    // ACP Antigravity integration & SSE streaming
    route.get("/acp/status", ai::status);
    route.get("/acp/config", ai::get_config);
    route.post("/acp/config", ai::update_config);
    route.post("/questions/{id}/ai/start", ai::start_session);
    route.post("/questions/{id}/ai/ask", ai::ask_question);
    route.get("/questions/{id}/ai/session/{session_id}", ai::load_session);
    route.post("/questions/{id}/ai/session/{session_id}/clear", ai::clear_session);
    route.post("/questions/{id}/ai/session/{session_id}/delete", ai::delete_session);
    route.post("/ai/sessions/{session_id}/messages", ai::send_message);
    route.post("/ai/sessions/{session_id}/messages/{message_id}/edit", ai::edit_message);
    route.get("/ai/uploads/{filename}", ai::uploaded_image);
    route.get("/ai/turns/{turn_id}/stream", ai::stream_turn);
    route.post("/ai/turns/{turn_id}/cancel", ai::cancel_turn);

    // Export & reset
    route.get("/export/familiarity.json", settings::export_familiarity);
    route.post("/settings/reset-familiarity", settings::reset_familiarity);
}
