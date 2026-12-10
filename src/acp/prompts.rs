use serde::{Deserialize, Serialize};

use crate::db::models::{QuestionWithSubs, SubquestionRow, familiarity_label};

const QUOTE_PREFIX: &str = "[[QUOTE]]";
const QUOTE_SUFFIX: &str = "[[/QUOTE]]\n";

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
    match quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => {
            let trimmed_q = truncate_chars(q, 1_500);
            format!("{QUOTE_PREFIX}{trimmed_q}{QUOTE_SUFFIX}{}", message.trim())
        }
        None => message.trim().to_string(),
    }
}

pub fn decode_user_message_with_quote(stored: &str) -> (Option<String>, String) {
    if let Some(rest) = stored.strip_prefix(QUOTE_PREFIX)
        && let Some((quote, body)) = rest.split_once(QUOTE_SUFFIX)
    {
        return (Some(quote.to_string()), body.to_string());
    }
    (None, stored.to_string())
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

pub fn build_initial_prompt(
    question: &QuestionWithSubs,
    target_sub: Option<&SubquestionRow>,
    mode: TutorMode,
    notes_text: &str,
) -> (String, String) {
    let user_label = match target_sub {
        Some(sub) => format!("{} — подвопрос {} «{}»", mode.display_title(), sub.id, sub.title),
        None => format!("{} по вопросу №{}", mode.display_title(), question.id),
    };

    let ctx = build_question_context(question, target_sub, notes_text);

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
         Не используй инструменты редактирования файлов — вся необходимая база уже приведена ниже.\n\n\
         {ctx}\n\n\
         ## Инструкция режима:\n{mode_instruction}",
    );

    (user_label, full_prompt)
}

pub fn build_ask_prompt(
    question: &QuestionWithSubs,
    user_question: &str,
    selected_quote: Option<&str>,
    notes_text: &str,
) -> (String, String) {
    let stored_display = encode_user_message_with_quote(selected_quote, user_question);
    let ctx = build_question_context(question, None, notes_text);

    let quote_section = match selected_quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!(
            "\n\n## Выделенный студентом фрагмент конспекта:\n> {}\n",
            truncate_chars(q, 1_500).replace('\n', "\n> ")
        ),
        None => String::new(),
    };

    let full_prompt = format!(
        "Ты — понятный и точный экзаменационный тьютор по дисциплине «Проектирование информационных систем» (СГУ, экзамен Папшева). Отвечай на русском языке в формате Markdown.\n\
         Конспект текущего вопроса приведён ниже. Если вопрос студента затрагивает другие билеты курса, ты можешь прочитать или поискать их в `data/tickets/sections/` и `data/questions.json` (только чтение, файлы не изменяй).\n\n\
         {ctx}{quote_section}\n\
         ## Вопрос студента:\n{}\n\n\
         ## Инструкция:\nОтветь чётко, по существу и без воды, опираясь на конспект билета (и другие билеты в `data/tickets/sections/`, если студент спрашивает про них). Если студент выделил конкретный фрагмент, сфокусируй объяснение именно на нём (при необходимости приведи короткий пример или аналогию).",
        user_question.trim()
    );

    (stored_display, full_prompt)
}

pub fn build_ask_followup_prompt(
    question: &QuestionWithSubs,
    user_question: &str,
    selected_quote: Option<&str>,
) -> String {
    let quote_section = match selected_quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!(
            "\nВыделенный студентом фрагмент конспекта:\n> {}\n",
            truncate_chars(q, 1_500).replace('\n', "\n> ")
        ),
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
    mode: TutorMode,
) -> String {
    if mode == TutorMode::Ask {
        return build_ask_followup_prompt(question, user_message, None);
    }

    format!(
        "Контекст: вопрос №{} «{}» (режим: {}).\n\
         Ответ студента / реплика:\n{}\n\n\
         Ответь по существу на русском языке в Markdown. Если это проверка знаний или тренировка структуры — оцени ответ, укажи пробелы по конспекту, предложи уровень ознакомления (0/1/2) и при необходимости задай следующий вопрос.",
        question.id,
        question.title,
        mode.display_title(),
        user_message.trim(),
    )
}
