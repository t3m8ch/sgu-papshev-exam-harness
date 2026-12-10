use serde::{Deserialize, Serialize};

use crate::db::models::{AcpMessageRow, QuestionWithSubs, SubquestionRow, familiarity_label};

const QUOTE_PREFIX: &str = "[[QUOTE]]";
const QUOTE_MSG_PREFIX: &str = "[[QUOTE:msg=";
const QUOTE_SUFFIX: &str = "[[/QUOTE]]\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedUserMessage {
    pub quote: Option<String>,
    pub quote_msg_id: Option<i64>,
    pub body: String,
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
}

impl TutorMode {
    pub fn from_param(value: &str) -> Self {
        match value {
            "explain_deep" | "deep" => Self::ExplainDeep,
            "quiz" => Self::Quiz,
            "structure_drill" | "structure" => Self::StructureDrill,
            "ask" => Self::Ask,
            "follow_up" => Self::FollowUp,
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

pub fn build_initial_prompt(
    question: &QuestionWithSubs,
    target_sub: Option<&SubquestionRow>,
    mode: TutorMode,
    notes_text: &str,
    all_questions: &[QuestionWithSubs],
) -> (String, String) {
    let user_label = match target_sub {
        Some(sub) => format!("{} — подвопрос {} «{}»", mode.display_title(), sub.id, sub.title),
        None => format!("{} по вопросу №{}", mode.display_title(), question.id),
    };

    let ctx = build_question_context(question, target_sub, notes_text);
    let course_map = build_course_map(all_questions);

    let mode_instruction = match mode {
        TutorMode::ExplainSurface => {
            "Задача (Фаза 1 — поверхностное погружение): дай чёткий, компактный и легко запоминаемый разбор за 2–3 минуты чтения. Опирайся строго на конспект билета ниже. Выдели: (1) главную суть в 2 предложениях, (2) ключевые опорные тезисы по подвопросам, (3) на что обратить внимание на экзамене. В конце предложи 1 короткий проверочный вопрос."
        }
        TutorMode::ExplainDeep => {
            "Задача (Фаза 2 — глубокое погружение): проведи строгий экзаменационный разбор. Опирайся на конспект ниже, раскрой определения, механизмы, сравнения, границы применимости и типичные каверзные уточнения преподавателя по всем подвопросам."
        }
        TutorMode::Quiz => {
            "Задача: проведи активную проверку знаний. НЕ вываливай сразу весь ответ! Задай студенту ровно ОДИН конкретный вопрос (в первую очередь по целевому подвопросу или слабому подвопросу с уровнем 0/1) и дождись его ответа. Когда студент ответит, оцени точность строго по конспекту и предложи оценку (0 — не знаком, 1 — поверхностно, 2 — глубоко)."
        }
        TutorMode::StructureDrill => {
            "Задача: тренировка структуры ответа. У этого вопроса структура НЕ выводится тривиально из формулировки. Попроси студента перечислить без подсказок, из каких основных частей/осей/разделов состоит ответ на этот вопрос, и дождись его ответа."
        }
        TutorMode::Ask => {
            "Задача: ответь точно и понятно на вопрос студента, опираясь на конспект билета."
        }
        TutorMode::FollowUp => "Продолжи диалог с опорой на конспект билета.",
    };

    let full_prompt = format!(
        "Ты — строгий, но дружелюбный экзаменационный тьютор по дисциплине «Проектирование информационных систем» (СГУ, экзамен Папшева). Отвечай на русском языке в формате Markdown.\n\
         Тебе доступны материалы всего курса: ниже дана карта всех 40 вопросов (с путями к `data/tickets/sections/*.typ`) и полный конспект текущего вопроса. При необходимости можешь читать другие файлы конспектов в `data/tickets/sections/` (только чтение, файлы не изменяй).\n\n\
         {ctx}{course_map}\n\n\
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
) -> (String, String) {
    let stored_display = encode_user_message_with_quote(selected_quote, user_question);
    let ctx = build_question_context(question, None, notes_text);
    let course_map = build_course_map(all_questions);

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
         {ctx}{course_map}{quote_section}\n\
         ## Вопрос студента:\n{}\n\n\
         ## Инструкция:\nОтветь чётко, по существу и без воды, опираясь на конспект билета (и другие билеты в `data/tickets/sections/`, если студент спрашивает про них — указывай номера вопросов и билетов). Если студент выделил конкретный фрагмент, сфокусируй объяснение именно на нём.",
        user_question.trim()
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

    format!(
        "Контекст: вопрос №{} «{}» (режим: вопрос по конспекту).{quote_section}\n\
         Вопрос студента:\n{}\n\n\
         Ответь чётко и понятно на русском языке в Markdown с опорой на конспект билета.",
        question.id,
        question.title,
        user_question.trim(),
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

    format!(
        "Контекст: вопрос №{} «{}» (режим: {}).{quote_section}\n\
         Ответ студента / реплика:\n{}\n\n\
         Ответь по существу на русском языке в Markdown. Если это проверка знаний или тренировка структуры — оцени ответ, укажи пробелы по конспекту, предложи уровень ознакомления (0/1/2) и при необходимости задай следующий вопрос.",
        question.id,
        question.title,
        mode.display_title(),
        user_message.trim(),
    )
}

pub fn build_recovery_prompt(
    question: &QuestionWithSubs,
    target_sub: Option<&SubquestionRow>,
    mode: TutorMode,
    notes_text: &str,
    all_questions: &[QuestionWithSubs],
    prior_messages: &[AcpMessageRow],
    latest_user_message: &str,
    latest_quote: Option<&str>,
) -> String {
    let ctx = build_question_context(question, target_sub, notes_text);
    let course_map = build_course_map(all_questions);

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
                    match q {
                        Some(quote) => format!(
                            "**Студент** (цитата: «{}»):\n{}",
                            truncate_chars(&quote, 400),
                            truncate_chars(&body, 1_500)
                        ),
                        None => format!("**Студент**:\n{}", truncate_chars(&body, 1_500)),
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
         {ctx}{course_map}{history_section}{quote_section}\n\n\
         ## Новое сообщение студента (режим: {}):\n{}\n\n\
         ## Инструкция:\n{mode_hint}",
        mode.display_title(),
        latest_user_message.trim(),
    )
}
