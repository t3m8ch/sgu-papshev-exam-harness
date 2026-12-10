use serde::{Deserialize, Serialize};

use crate::db::models::{
    AcpMessageRow, QuestionWithSubs, SubquestionRow, TutorMemoryRow, familiarity_label,
};
use crate::domain::typst_render::html_escape;

const QUOTE_PREFIX: &str = "[[QUOTE]]";
const QUOTE_MSG_PREFIX: &str = "[[QUOTE:msg=";
const QUOTE_SUFFIX: &str = "[[/QUOTE]]\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedUserMessage {
    pub quote: Option<String>,
    pub quote_msg_id: Option<i64>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserMessageBlock {
    Text(String),
    Quote { text: String, msg_id: Option<i64> },
}

fn parse_ai_quote_ref(line_after_gt: &str) -> (Option<i64>, &str) {
    let trimmed = line_after_gt.trim_start();
    if let Some(rest) = trimmed.strip_prefix("[ai#")
        && let Some((id_str, after)) = rest.split_once(']')
        && let Ok(id) = id_str.parse::<i64>()
        && id > 0
    {
        return (Some(id), after.strip_prefix(' ').unwrap_or(after));
    }
    (None, line_after_gt)
}

/// Splits a user message body into interleaved plain-text and inline `> ...` / `> [ai#ID] ...` quote blocks.
pub fn parse_user_message_blocks(body: &str) -> Vec<UserMessageBlock> {
    let mut blocks: Vec<UserMessageBlock> = Vec::new();
    let mut text_lines: Vec<&str> = Vec::new();
    let mut quote_lines: Vec<String> = Vec::new();
    let mut quote_msg_id: Option<i64> = None;
    let mut in_quote = false;

    let flush_text = |buf: &mut Vec<&str>, out: &mut Vec<UserMessageBlock>| {
        let joined = buf.join("\n");
        let trimmed = joined.trim_matches('\n');
        if !trimmed.trim().is_empty() {
            out.push(UserMessageBlock::Text(trimmed.to_string()));
        }
        buf.clear();
    };

    let flush_quote = |buf: &mut Vec<String>,
                       mid: &mut Option<i64>,
                       out: &mut Vec<UserMessageBlock>| {
        let joined = buf.join("\n").trim().to_string();
        if !joined.is_empty() {
            out.push(UserMessageBlock::Quote {
                text: joined,
                msg_id: mid.take(),
            });
        } else {
            *mid = None;
        }
        buf.clear();
    };

    for raw_line in body.lines() {
        let trimmed_start = raw_line.trim_start();
        if let Some(after_gt_raw) = trimmed_start.strip_prefix('>') {
            let after_gt = after_gt_raw.strip_prefix(' ').unwrap_or(after_gt_raw);
            let (line_ref_id, clean_line) = parse_ai_quote_ref(after_gt);

            if !in_quote {
                flush_text(&mut text_lines, &mut blocks);
                in_quote = true;
                quote_msg_id = line_ref_id;
                quote_lines.push(clean_line.to_string());
            } else if line_ref_id.is_some() {
                // Adjacent `> [ai#ID]` starts a separate clickable quote block
                flush_quote(&mut quote_lines, &mut quote_msg_id, &mut blocks);
                quote_msg_id = line_ref_id;
                quote_lines.push(clean_line.to_string());
            } else {
                quote_lines.push(after_gt.to_string());
            }
        } else {
            if in_quote {
                flush_quote(&mut quote_lines, &mut quote_msg_id, &mut blocks);
                in_quote = false;
            }
            text_lines.push(raw_line);
        }
    }

    if in_quote {
        flush_quote(&mut quote_lines, &mut quote_msg_id, &mut blocks);
    } else {
        flush_text(&mut text_lines, &mut blocks);
    }

    blocks
}

/// Renders a user message body (with interleaved text and inline quotes) into safe HTML.
pub fn render_user_message_html(body: &str) -> String {
    if body.trim().is_empty() {
        return String::new();
    }
    let blocks = parse_user_message_blocks(body);
    if blocks.is_empty() {
        return format!(
            r#"<div class="whitespace-pre-wrap">{}</div>"#,
            html_escape(body)
        );
    }

    let mut html = String::new();
    for block in blocks {
        match block {
            UserMessageBlock::Text(text) => {
                html.push_str(r#"<div class="whitespace-pre-wrap">"#);
                html.push_str(&html_escape(&text));
                html.push_str("</div>");
            }
            UserMessageBlock::Quote {
                text,
                msg_id: Some(mid),
            } => {
                html.push_str(&format!(
                    r#"<button type="button" onclick="jumpToAiMessage({mid})" data-jump-msg-id="{mid}" class="block w-full text-left border-l-2 border-primary-content/70 bg-primary-content/10 hover:bg-primary-content/20 rounded-r-md px-2.5 py-1.5 text-xs transition-colors cursor-pointer" title="Перейти к цитируемому сообщению ИИ"><span class="block text-[10px] uppercase tracking-wider opacity-75 mb-0.5">↩ Цитата из ответа ИИ</span><span class="block italic line-clamp-4 whitespace-pre-wrap opacity-95">{}</span></button>"#,
                    html_escape(&text)
                ));
            }
            UserMessageBlock::Quote { text, msg_id: None } => {
                html.push_str(&format!(
                    r#"<blockquote class="border-l-2 border-primary-content/60 bg-primary-content/10 rounded-r-md px-2.5 py-1.5 text-xs opacity-90 italic line-clamp-4 whitespace-pre-wrap">{}</blockquote>"#,
                    html_escape(&text)
                ));
            }
        }
    }
    html
}

/// Strips internal `[ai#ID]` markers from inline quotes so the LLM receives clean Markdown quotes.
pub fn clean_user_message_for_prompt(body: &str) -> String {
    body.lines()
        .map(|line| {
            let trimmed_start = line.trim_start();
            if let Some(after_gt_raw) = trimmed_start.strip_prefix('>') {
                let after_gt = after_gt_raw.strip_prefix(' ').unwrap_or(after_gt_raw);
                let (ref_id, clean) = parse_ai_quote_ref(after_gt);
                if ref_id.is_some() {
                    return format!("> {clean}");
                }
            }
            line.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TutorMode {
    ExplainSurface,
    ExplainDeep,
    Quiz,
    StructureDrill,
    Ask,
    FollowUp,
    Global,
}

impl TutorMode {
    pub fn from_param(value: &str) -> Self {
        match value {
            "explain_deep" | "deep" => Self::ExplainDeep,
            "quiz" => Self::Quiz,
            "structure_drill" | "structure" => Self::StructureDrill,
            "ask" => Self::Ask,
            "follow_up" => Self::FollowUp,
            "global" => Self::Global,
            _ => Self::ExplainSurface,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExplainSurface => "explain_surface",
            Self::ExplainDeep => "explain_deep",
            Self::Quiz => "quiz",
            Self::StructureDrill => "structure_drill",
            Self::Ask => "ask",
            Self::FollowUp => "follow_up",
            Self::Global => "global",
        }
    }

    pub fn display_title(self) -> &'static str {
        match self {
            Self::ExplainSurface => "Краткое объяснение (Фаза 1)",
            Self::ExplainDeep => "Глубокий разбор (Фаза 2)",
            Self::Quiz => "Проверка знаний",
            Self::StructureDrill => "Проверка структуры ответа",
            Self::Ask => "Вопрос по конспекту",
            Self::FollowUp => "Диалог с тьютором",
            Self::Global => "Глобальный чат",
        }
    }
}

pub fn encode_user_message_with_quote(quote: Option<&str>, message: &str) -> String {
    encode_user_message_with_quote_ref(quote, None, message)
}

pub fn encode_user_message_with_quote_ref(
    quote: Option<&str>,
    quote_msg_id: Option<i64>,
    message: &str,
) -> String {
    match quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => {
            let trimmed_q = truncate_chars(q, 1_500);
            match quote_msg_id.filter(|&id| id > 0) {
                Some(mid) => format!(
                    "{QUOTE_MSG_PREFIX}{mid}]]{trimmed_q}{QUOTE_SUFFIX}{}",
                    message.trim()
                ),
                None => format!("{QUOTE_PREFIX}{trimmed_q}{QUOTE_SUFFIX}{}", message.trim()),
            }
        }
        None => message.trim().to_string(),
    }
}

pub fn decode_user_message_meta(stored: &str) -> DecodedUserMessage {
    if let Some(rest) = stored.strip_prefix(QUOTE_MSG_PREFIX)
        && let Some((id_part, after_id)) = rest.split_once("]]")
        && let Ok(msg_id) = id_part.parse::<i64>()
        && let Some((quote, body)) = after_id.split_once(QUOTE_SUFFIX)
    {
        return DecodedUserMessage {
            quote: Some(quote.to_string()),
            quote_msg_id: Some(msg_id),
            body: body.to_string(),
        };
    }

    if let Some(rest) = stored.strip_prefix(QUOTE_PREFIX)
        && let Some((quote, body)) = rest.split_once(QUOTE_SUFFIX)
    {
        return DecodedUserMessage {
            quote: Some(quote.to_string()),
            quote_msg_id: None,
            body: body.to_string(),
        };
    }

    DecodedUserMessage {
        quote: None,
        quote_msg_id: None,
        body: stored.to_string(),
    }
}

pub fn decode_user_message_with_quote(stored: &str) -> (Option<String>, String) {
    let decoded = decode_user_message_meta(stored);
    (decoded.quote, decoded.body)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("…");
            break;
        }
        out.push(ch);
    }
    out
}

fn build_question_context(
    question: &QuestionWithSubs,
    target_sub: Option<&SubquestionRow>,
    notes_text: &str,
) -> String {
    let subs_list = question
        .subquestions
        .iter()
        .map(|s| {
            let struct_tag = if s.is_structure { " [СТРУКТУРА]" } else { "" };
            let target_tag = if target_sub.is_some_and(|t| t.id == s.id) {
                " <-- ЦЕЛЬ"
            } else {
                ""
            };
            format!(
                "- {} ({}{}): {} [уровень: {} — {}]{}",
                s.id,
                if s.is_structure { "состав" } else { "атомарный" },
                struct_tag,
                s.title,
                s.familiarity,
                familiarity_label(s.familiarity),
                target_tag
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let notes_excerpt = truncate_chars(notes_text.trim(), 12_000);

    format!(
        "## Метаданные вопроса №{}\n\
         - Название: {}\n\
         - Раздел: {}\n\
         - Тип: {} | Объём: {} | Дрочность: {}\n\
         - Частота в билетах: {:.1}% ({} из 22)\n\
         - Структура тривиально выводится из формулировки: {}\n\n\
         ## Подвопросы и текущая изученность:\n{}\n\n\
         ## Исходный конспект из билетов (Typst):\n```typst\n{}\n```",
        question.id,
        question.title,
        question.section,
        question.question_type,
        question.volume,
        question.grind,
        question.ticket_frequency_pct,
        question.ticket_count,
        if question.structure_deducible {
            "да"
        } else {
            "нет (нужно отдельно учить структуру)"
        },
        subs_list,
        notes_excerpt,
    )
}

fn build_course_map(all_questions: &[QuestionWithSubs]) -> String {
    if all_questions.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = all_questions
        .iter()
        .map(|q| {
            let tickets = q
                .tickets
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let files = q.source_files.join(",");
            let subs = q
                .subquestions
                .iter()
                .map(|s| s.title.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            format!("№{} [{}] (билеты: {}): {} — {}", q.id, files, tickets, q.title, subs)
        })
        .collect();
    format!("\n\n## Карта всех {} вопросов и 22 билетов курса:\n{}", all_questions.len(), lines.join("\n"))
}

fn build_memory_section(memories: &[TutorMemoryRow], current_question_id: i64) -> String {
    let entries = if memories.is_empty() {
        "_Записей пока нет._".to_string()
    } else {
        memories
            .iter()
            .map(|m| {
                let scope_label = match m.question_id {
                    Some(qid) => format!("вопрос №{qid}"),
                    None => "global".to_string(),
                };
                format!("- [#{} | {} | {}] {}", m.id, scope_label, m.category, m.content)
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "\n\n## Долговременная память о студенте (MCP `tutor_memory`):\n\
         {entries}\n\n\
         ### Как работать с памятью (MCP-инструменты `memory_list`, `memory_add`, `memory_update`, `memory_delete`):\n\
         - Опирайся на записи выше: используй придуманные студентом мнемоники и формулировки, учитывай его стиль обучения и точечно перепроверяй старые пробелы.\n\
         - Вызывай `memory_add` / `memory_update` / `memory_delete` **только** когда в диалоге появилось что-то долгосрочно ценное:\n\
           1. `mnemonic` (`scope=\"question\"`, `question_id={current_question_id}`): личная ментальная модель, схема, аналогия или «слово-лампочка», которую студент сам придумал или одобрил.\n\
           2. `weak_spot` (`scope=\"question\"`, `question_id={current_question_id}`): устойчивый пробел или путаница, которую стоит контрольно перепроверить позже. Когда пробел уверенно закрыт — удали его через `memory_delete(id)`.\n\
           3. `preference` (`scope=\"global\"`): явное предпочтение формата обучения/общения (например, стиль заучивания, диктовка).\n\
           4. `bridge` (`scope=\"global\"` или `\"question\"`): кросс-билетная связка или отложенная договорённость (например, «добить классификацию в вопросе №18»).\n\
         - Если студент доработал существующую мнемонику или формулировку — обновляй старую запись через `memory_update(id, ...)`, не плоди дубликаты.\n\
         - **НЕ записывай:** факты из конспектов (они уже есть в `.typ`), текущие числовые оценки 0/1/2, разовые обычные вопросы без личного инсайта и явные опечатки голосовой диктовки. В большинстве обычных ходов вызывать инструменты памяти не нужно.\n\n\
         ### Управление оценками изученности (MCP-инструменты `subquestion_list`, `subquestion_set_familiarity`):\n\
         - Ты можешь **сам обновлять степень изученности подвопросов** (`0` — не знаком, `1` — поверхностно, `2` — глубоко) через `subquestion_set_familiarity(subquestion_id, level, reason)` — интерфейс харнесса обновится автоматически.\n\
         - **Когда вызывать `subquestion_set_familiarity`:**\n\
           - В квизе (`Quiz`) или проверке структуры (`StructureDrill`), когда студент реально ответил по конкретному подвопросу (или честно сказал «не помню»): сразу выставляй честную оценку (`2` — уверенно и точно по конспекту; `1` — суть понимает, но есть заметные пропуски/неточные формулировки; `0` — не помнит или принципиально спутал).\n\
           - Когда студент прямо просит поставить/обновить оценку по подвопросу.\n\
         - **Когда НЕ менять оценку:**\n\
           - В обычном вопросе (`Ask`) или объяснении (`Explain`), пока студент сам не воспроизвёл материал и не попросил оценить.\n\
           - Не занижай оценку из-за очевидных артефактов голосовой диктовки — сначала уточни.\n\
         - После вызова `subquestion_set_familiarity` кратко укажи в ответе, какую оценку выставил (например: *«Обновил оценку **7.2 → 2 (глубоко)**»*)."
    )
}

pub fn build_initial_prompt(
    question: &QuestionWithSubs,
    target_sub: Option<&SubquestionRow>,
    mode: TutorMode,
    notes_text: &str,
    all_questions: &[QuestionWithSubs],
    memories: &[TutorMemoryRow],
) -> (String, String) {
    let user_label = match target_sub {
        Some(sub) => format!("{} — подвопрос {} «{}»", mode.display_title(), sub.id, sub.title),
        None => format!("{} по вопросу №{}", mode.display_title(), question.id),
    };

    let ctx = build_question_context(question, target_sub, notes_text);
    let course_map = build_course_map(all_questions);
    let memory_section = build_memory_section(memories, question.id);

    let mode_instruction = match mode {
        TutorMode::ExplainSurface => {
            "Задача (Фаза 1 — поверхностное погружение): дай чёткий, компактный и легко запоминаемый разбор за 2–3 минуты чтения. Опирайся строго на конспект билета ниже. Выдели: (1) главную суть в 2 предложениях, (2) ключевые опорные тезисы по подвопросам, (3) на что обратить внимание на экзамене. В конце предложи 1 короткий проверочный вопрос."
        }
        TutorMode::ExplainDeep => {
            "Задача (Фаза 2 — глубокое погружение): проведи строгий экзаменационный разбор. Опирайся на конспект ниже, раскрой определения, механизмы, сравнения, границы применимости и типичные каверзные уточнения преподавателя по всем подвопросам."
        }
        TutorMode::Quiz => {
            "Задача: проведи активную проверку знаний. НЕ вываливай сразу весь ответ! Задай студенту ровно ОДИН конкретный вопрос (в первую очередь по целевому подвопросу или слабому подвопросу с уровнем 0/1) и дождись его ответа. Когда студент ответит, оцени точность строго по конспекту и сразу обнови уровень подвопроса через MCP-инструмент `subquestion_set_familiarity(subquestion_id, level, reason)` (0 — не знаком, 1 — поверхностно, 2 — глубоко)."
        }
        TutorMode::StructureDrill => {
            "Задача: тренировка структуры ответа. У этого вопроса структура НЕ выводится тривиально из формулировки. Попроси студента перечислить без подсказок, из каких основных частей/осей/разделов состоит ответ на этот вопрос, и дождись его ответа."
        }
        TutorMode::Ask => {
            "Задача: ответь точно и понятно на вопрос студента, опираясь на конспект билета."
        }
        TutorMode::FollowUp => "Продолжи диалог с опорой на конспект билета.",
        TutorMode::Global => "Свободный диалог по всему курсу с опорой на конспекты билетов.",
    };

    let full_prompt = format!(
        "Ты — строгий, но дружелюбный экзаменационный тьютор по дисциплине «Проектирование информационных систем» (СГУ, экзамен Папшева). Отвечай на русском языке в формате Markdown.\n\
         Тебе доступны материалы всего курса: ниже дана карта всех 40 вопросов (с путями к `data/tickets/sections/*.typ`) и полный конспект текущего вопроса. При необходимости можешь читать другие файлы конспектов в `data/tickets/sections/` (только чтение, файлы не изменяй).\n\n\
         {ctx}{course_map}{memory_section}\n\n\
         ## Инструкция режима:\n{mode_instruction}",
    );

    (user_label, full_prompt)
}

pub fn build_ask_prompt(
    question: &QuestionWithSubs,
    user_question: &str,
    selected_quote: Option<&str>,
    notes_text: &str,
    all_questions: &[QuestionWithSubs],
    memories: &[TutorMemoryRow],
) -> (String, String) {
    let stored_display = encode_user_message_with_quote(selected_quote, user_question);
    let ctx = build_question_context(question, None, notes_text);
    let course_map = build_course_map(all_questions);
    let memory_section = build_memory_section(memories, question.id);

    let quote_section = match selected_quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!(
            "\n\n## Выделенный студентом фрагмент конспекта:\n> {}\n",
            truncate_chars(q, 1_500).replace('\n', "\n> ")
        ),
        None => String::new(),
    };

    let full_prompt = format!(
        "Ты — понятный и точный экзаменационный тьютор по дисциплине «Проектирование информационных систем» (СГУ, экзамен Папшева). Отвечай на русском языке в формате Markdown.\n\
         Тебе доступны материалы всего курса: ниже дана карта всех 40 вопросов (с путями к `data/tickets/sections/*.typ`) и полный конспект текущего вопроса. Если вопрос студента затрагивает другие билеты или темы, обязательно проверь нужные файлы в `data/tickets/sections/` с помощью инструментов чтения/поиска (только чтение, файлы не изменяй).\n\n\
         {ctx}{course_map}{memory_section}{quote_section}\n\
         ## Вопрос студента:\n{}\n\n\
         ## Инструкция:\nОтветь чётко, по существу и без воды, опираясь на конспект билета (и другие билеты в `data/tickets/sections/`, если студент спрашивает про них — указывай номера вопросов и билетов). Если студент выделил конкретный фрагмент, сфокусируй объяснение именно на нём.",
        clean_user_message_for_prompt(user_question.trim())
    );

    (stored_display, full_prompt)
}

pub fn build_ask_followup_prompt(
    question: &QuestionWithSubs,
    user_question: &str,
    selected_quote: Option<&str>,
    quote_from_ai: bool,
) -> String {
    let quote_section = match selected_quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => {
            let heading = if quote_from_ai {
                "Цитата из предыдущего ответа тьютора"
            } else {
                "Выделенный студентом фрагмент конспекта"
            };
            format!(
                "\n{heading}:\n> {}\n",
                truncate_chars(q, 1_500).replace('\n', "\n> ")
            )
        }
        None => String::new(),
    };

    let cleaned_q = clean_user_message_for_prompt(user_question.trim());
    format!(
        "Контекст: вопрос №{} «{}» (режим: вопрос по конспекту).{quote_section}\n\
         Вопрос студента:\n{cleaned_q}\n\n\
         Ответь чётко и понятно на русском языке в Markdown с опорой на конспект билета.",
        question.id,
        question.title,
    )
}

pub fn build_followup_prompt(
    question: &QuestionWithSubs,
    user_message: &str,
    selected_quote: Option<&str>,
    quote_from_ai: bool,
    mode: TutorMode,
) -> String {
    if mode == TutorMode::Ask {
        return build_ask_followup_prompt(question, user_message, selected_quote, quote_from_ai);
    }

    let quote_section = match selected_quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => {
            let heading = if quote_from_ai {
                "Цитата из предыдущего ответа тьютора"
            } else {
                "Выделенный студентом фрагмент конспекта"
            };
            format!(
                "\n{heading}:\n> {}\n",
                truncate_chars(q, 1_500).replace('\n', "\n> ")
            )
        }
        None => String::new(),
    };

    let cleaned_msg = clean_user_message_for_prompt(user_message.trim());
    format!(
        "Контекст: вопрос №{} «{}» (режим: {}).{quote_section}\n\
         Ответ студента / реплика:\n{cleaned_msg}\n\n\
         Ответь по существу на русском языке в Markdown. Если это проверка знаний или тренировка структуры — оцени ответ, укажи пробелы по конспекту, обнови уровень подвопроса через MCP-инструмент `subquestion_set_familiarity` (если студент ответил по конкретному подвопросу) и при необходимости задай следующий вопрос.",
        question.id,
        question.title,
        mode.display_title(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_recovery_prompt(
    question: &QuestionWithSubs,
    target_sub: Option<&SubquestionRow>,
    mode: TutorMode,
    notes_text: &str,
    all_questions: &[QuestionWithSubs],
    memories: &[TutorMemoryRow],
    prior_messages: &[AcpMessageRow],
    latest_user_message: &str,
    latest_quote: Option<&str>,
) -> String {
    let ctx = build_question_context(question, target_sub, notes_text);
    let course_map = build_course_map(all_questions);
    let memory_section = build_memory_section(memories, question.id);

    let relevant: Vec<&AcpMessageRow> = prior_messages
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .collect();
    let tail_start = relevant.len().saturating_sub(12);
    let history_section = if relevant[tail_start..].is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = relevant[tail_start..]
            .iter()
            .map(|m| {
                if m.role == "user" {
                    let (q, body) = decode_user_message_with_quote(&m.content);
                    let clean_body = clean_user_message_for_prompt(&body);
                    match q {
                        Some(quote) => format!(
                            "**Студент** (цитата: «{}»):\n{}",
                            truncate_chars(&quote, 400),
                            truncate_chars(&clean_body, 1_500)
                        ),
                        None => format!("**Студент**:\n{}", truncate_chars(&clean_body, 1_500)),
                    }
                } else {
                    format!("**Тьютор**:\n{}", truncate_chars(&m.content, 2_500))
                }
            })
            .collect();
        format!(
            "\n\n## Предыдущая история этого диалога (восстановлена после перезапуска сессии):\n{}",
            lines.join("\n\n---\n\n")
        )
    };

    let quote_section = match latest_quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!(
            "\n\n## Выделенный студентом фрагмент конспекта:\n> {}\n",
            truncate_chars(q, 1_500).replace('\n', "\n> ")
        ),
        None => String::new(),
    };

    let mode_hint = if mode == TutorMode::Ask {
        "Ответь чётко, по существу и без воды, опираясь на конспект билета и историю диалога выше."
    } else {
        "Продолжи диалог в том же режиме, опираясь на конспект билета и историю диалога выше."
    };

    format!(
        "Ты — понятный и точный экзаменационный тьютор по дисциплине «Проектирование информационных систем» (СГУ, экзамен Папшева). Отвечай на русском языке в формате Markdown.\n\
         Сессия ACP была переподключена после перезапуска, поэтому ниже передан полный контекст и предыдущие реплики этого диалога — продолжай его естественно, не упоминай технические детали переподключения.\n\
         Тебе доступны материалы всего курса: ниже дана карта всех 40 вопросов (с путями к `data/tickets/sections/*.typ`) и конспект текущего вопроса (только чтение, файлы не изменяй).\n\n\
         {ctx}{course_map}{memory_section}{history_section}{quote_section}\n\n\
         ## Новое сообщение студента (режим: {}):\n{}\n\n\
         ## Инструкция:\n{mode_hint}",
        mode.display_title(),
        clean_user_message_for_prompt(latest_user_message.trim()),
    )
}

fn build_global_course_catalog(all_questions: &[QuestionWithSubs]) -> String {
    if all_questions.is_empty() {
        return String::new();
    }
    let blocks: Vec<String> = all_questions
        .iter()
        .map(|q| {
            let tickets = q
                .tickets
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let files = q.source_files.join(", ");
            let subs = q
                .subquestions
                .iter()
                .map(|s| {
                    let struct_tag = if s.is_structure { " [СТРУКТУРА]" } else { "" };
                    format!(
                        "  - {}{}: {} [{}]",
                        s.id, struct_tag, s.title, s.familiarity
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "### №{} · {} ({}, {} · билеты: {} · файлы: {} · прогресс: {}/{} поверхн., {}/{} глубоко)\n{}\n{}",
                q.id,
                q.question_type,
                q.grind,
                q.volume,
                tickets,
                files,
                q.surf_count,
                q.total_subs,
                q.deep_count,
                q.total_subs,
                q.title,
                subs
            )
        })
        .collect();

    format!(
        "\n\n## Полный каталог курса ({} вопросов, 22 билета; уровень подвопросов: [0] не знаком, [1] поверхностно, [2] глубоко):\n{}",
        all_questions.len(),
        blocks.join("\n\n")
    )
}

fn build_global_memory_section(memories: &[TutorMemoryRow]) -> String {
    let entries = if memories.is_empty() {
        "_Записей пока нет._".to_string()
    } else {
        memories
            .iter()
            .map(|m| {
                let scope_label = match m.question_id {
                    Some(qid) => format!("вопрос №{qid}"),
                    None => "global".to_string(),
                };
                format!(
                    "- [#{} | {} | {}] {}",
                    m.id, scope_label, m.category, m.content
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "\n\n## Долговременная память о студенте (MCP `tutor_memory`):\n\
         {entries}\n\n\
         ### Как работать с памятью (MCP-инструменты `memory_list`, `memory_add`, `memory_update`, `memory_delete`):\n\
         - Опирайся на записи выше: используй придуманные студентом мнемоники и формулировки, учитывай его стиль обучения и точечно перепроверяй старые пробелы.\n\
         - Вызывай `memory_add` / `memory_update` / `memory_delete` **только** когда в диалоге появилось что-то долгосрочно ценное:\n\
           1. `mnemonic` (`scope=\"question\"`, `question_id=1..40` или `scope=\"global\"` для общих схем по нескольким билетам): личная ментальная модель, схема, аналогия или «слово-лампочка».\n\
           2. `weak_spot` (`scope=\"question\"`, `question_id=1..40` или `scope=\"global\"`): устойчивый пробел/путаница. Когда пробел уверенно закрыт — удали через `memory_delete(id)`.\n\
           3. `preference` (`scope=\"global\"`): явное предпочтение формата обучения/общения.\n\
           4. `bridge` (`scope=\"global\"` или `\"question\"`): кросс-билетная связка или отложенная договорённость.\n\
         - Если студент доработал существующую мнемонику — обновляй старую запись через `memory_update(id, ...)`, не плоди дубликаты.\n\
         - **НЕ записывай:** факты из конспектов, текущие числовые оценки 0/1/2, разовые обычные вопросы и опечатки голосовой диктовки.\n\n\
         ### Управление оценками изученности по всему курсу (MCP-инструменты `subquestion_list`, `subquestion_set_familiarity`):\n\
         - Ты можешь **обновлять степень изученности любых подвопросов сразу из нескольких вопросов/билетов** (`0` — не знаком, `1` — поверхностно, `2` — глубоко) через `subquestion_set_familiarity(subquestion_id, level, reason)` — прогресс в интерфейсе харнесса обновится автоматически.\n\
         - Когда студент проходит сквозное обучение или квиз по кластеру тем (например, все стандарты, все паттерны или все диаграммы) и реально воспроизвёл материал, покрывающий несколько подвопросов из разных вопросов — смело обновляй **каждый** проверенный подвопрос отдельным вызовом `subquestion_set_familiarity`.\n\
         - **Не меняй оценку**, пока студент сам не воспроизвёл материал (или прямо не попросил поставить оценку). Не занижай из-за артефактов голосовой диктовки — сначала уточни.\n\
         - После обновлений кратко перечисли в ответе выставленные оценки (например: *«Обновил оценки: **6.2 → 2**, **7.4 → 2**, **13.1 → 1**»*)."
    )
}

pub fn build_global_initial_prompt(
    user_message: &str,
    all_questions: &[QuestionWithSubs],
    memories: &[TutorMemoryRow],
) -> String {
    let catalog = build_global_course_catalog(all_questions);
    let memory_section = build_global_memory_section(memories);

    format!(
        "Ты — понятный, системный и дружелюбный экзаменационный тьютор по дисциплине «Проектирование информационных систем» (СГУ, экзамен Папшева). Отвечай на русском языке в формате Markdown.\n\
         Ты работаешь в режиме **Глобального чата по всему курсу** — этот диалог не привязан к одному конкретному вопросу. Студент использует этот режим, чтобы изучать пересекающиеся темы сразу по нескольким вопросам и билетам (например, заучить все стандарты разом, сравнить паттерны или диаграммы, провести сквозной квиз по слабым подвопросам).\n\
         Тебе доступны все конспекты курса в файлах `data/tickets/sections/*.typ` (только чтение, файлы не изменяй). Когда студент спрашивает про группу тем, стандарты или конкретные вопросы — **обязательно прочитай нужные `.typ`-файлы**, опирайся на точные формулировки из конспектов, своди пересечения в единую систему и явно указывай номера вопросов, подвопросов и билетов (например, `№6`, `7.4`, билеты 6, 7).\
         {catalog}{memory_section}\n\n\
         ## Сообщение студента:\n{}\n\n\
         ## Инструкция:\nОтветь чётко, структурно и по существу. Если студент хочет выучить или проверить блок тем — предложи чёткий пошаговый план или начни с первого компактного шага/вопроса, не перегружая одной гигантской простынёй без запроса.",
        clean_user_message_for_prompt(user_message.trim()),
    )
}

pub fn build_global_followup_prompt(
    user_message: &str,
    selected_quote: Option<&str>,
    quote_from_ai: bool,
) -> String {
    let quote_section = match selected_quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => {
            let heading = if quote_from_ai {
                "Цитата из предыдущего ответа тьютора"
            } else {
                "Цитата"
            };
            format!(
                "\n{heading}:\n> {}\n",
                truncate_chars(q, 1_500).replace('\n', "\n> ")
            )
        }
        None => String::new(),
    };

    let cleaned_msg = clean_user_message_for_prompt(user_message.trim());
    format!(
        "Контекст: Глобальный чат по всему курсу (все 40 вопросов и 22 билета).{quote_section}\n\
         Сообщение студента:\n{cleaned_msg}\n\n\
         Ответь по существу на русском языке в Markdown с опорой на конспекты в `data/tickets/sections/*.typ`. При проверке знаний обновляй оценки затронутых подвопросов через `subquestion_set_familiarity` (можно сразу по нескольким вопросам) и фиксируй ценные мнемоники/пробелы через `tutor_memory`."
    )
}

pub fn build_global_recovery_prompt(
    all_questions: &[QuestionWithSubs],
    memories: &[TutorMemoryRow],
    prior_messages: &[AcpMessageRow],
    latest_user_message: &str,
    latest_quote: Option<&str>,
) -> String {
    let catalog = build_global_course_catalog(all_questions);
    let memory_section = build_global_memory_section(memories);

    let relevant: Vec<&AcpMessageRow> = prior_messages
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .collect();
    let tail_start = relevant.len().saturating_sub(12);
    let history_section = if relevant[tail_start..].is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = relevant[tail_start..]
            .iter()
            .map(|m| {
                if m.role == "user" {
                    let (q, body) = decode_user_message_with_quote(&m.content);
                    let clean_body = clean_user_message_for_prompt(&body);
                    match q {
                        Some(quote) => format!(
                            "**Студент** (цитата: «{}»):\n{}",
                            truncate_chars(&quote, 400),
                            truncate_chars(&clean_body, 1_500)
                        ),
                        None => format!("**Студент**:\n{}", truncate_chars(&clean_body, 1_500)),
                    }
                } else {
                    format!("**Тьютор**:\n{}", truncate_chars(&m.content, 2_500))
                }
            })
            .collect();
        format!(
            "\n\n## Предыдущая история этого глобального диалога (восстановлена после перезапуска сессии):\n{}",
            lines.join("\n\n---\n\n")
        )
    };

    let quote_section = match latest_quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!(
            "\n\n## Цитата:\n> {}\n",
            truncate_chars(q, 1_500).replace('\n', "\n> ")
        ),
        None => String::new(),
    };

    format!(
        "Ты — понятный и системный экзаменационный тьютор по дисциплине «Проектирование информационных систем» (СГУ, экзамен Папшева). Отвечай на русском языке в формате Markdown.\n\
         Ты работаешь в режиме **Глобального чата по всему курсу** (не привязан к одному вопросу). Сессия ACP была переподключена, поэтому ниже передан полный каталог курса, память и последние реплики диалога — продолжай естественно, не упоминай технические детали переподключения.\n\
         Тебе доступны все конспекты курса в `data/tickets/sections/*.typ` (только чтение, файлы не изменяй).\
         {catalog}{memory_section}{history_section}{quote_section}\n\n\
         ## Новое сообщение студента:\n{}\n\n\
         ## Инструкция:\nПродолжи глобальный диалог естественно, опираясь на конспекты курса и историю выше. При проверке знаний обновляй оценки подвопросов через `subquestion_set_familiarity`.",
        clean_user_message_for_prompt(latest_user_message.trim()),
    )
}
