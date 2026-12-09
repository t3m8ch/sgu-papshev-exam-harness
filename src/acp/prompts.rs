use serde::{Deserialize, Serialize};

use crate::db::models::{QuestionWithSubs, SubquestionRow, familiarity_label};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TutorMode {
    ExplainSurface,
    ExplainDeep,
    Quiz,
    StructureDrill,
    FollowUp,
}

impl TutorMode {
    pub fn from_param(value: &str) -> Self {
        match value {
            "explain_deep" | "deep" => Self::ExplainDeep,
            "quiz" => Self::Quiz,
            "structure_drill" | "structure" => Self::StructureDrill,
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
            Self::FollowUp => "follow_up",
        }
    }

    pub fn display_title(self) -> &'static str {
        match self {
            Self::ExplainSurface => "Краткое объяснение (Фаза 1)",
            Self::ExplainDeep => "Глубокий разбор (Фаза 2)",
            Self::Quiz => "Проверка знаний",
            Self::StructureDrill => "Тренировка структуры ответа",
            Self::FollowUp => "Диалог с тьютором",
        }
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("\n...[конспект усечён]");
            break;
        }
        out.push(ch);
    }
    out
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
        TutorMode::FollowUp => "Продолжи диалог с опорой на конспект билета.",
    };

    let full_prompt = format!(
        "Ты — строгий, но дружелюбный экзаменационный тьютор по дисциплине «Проектирование информационных систем» (СГУ, экзамен Папшева). Отвечай на русском языке в формате Markdown.\n\
         Не используй инструменты редактирования файлов — вся необходимая база уже приведена ниже.\n\n\
         ## Метаданные вопроса №{}\n\
         - Название: {}\n\
         - Раздел: {}\n\
         - Тип: {} | Объём: {} | Дрочность: {}\n\
         - Частота в билетах: {:.1}% ({} из 22)\n\
         - Структура тривиально выводится из формулировки: {}\n\n\
         ## Подвопросы и текущая изученность:\n{}\n\n\
         ## Исходный конспект из билетов (Typst):\n```typst\n{}\n```\n\n\
         ## Инструкция режима:\n{}",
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
        mode_instruction,
    );

    (user_label, full_prompt)
}

pub fn build_followup_prompt(
    question: &QuestionWithSubs,
    user_message: &str,
    mode: TutorMode,
) -> String {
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
