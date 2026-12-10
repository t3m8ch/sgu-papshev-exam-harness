use std::collections::BTreeMap;
use std::path::Path;

use laravel::ErrorContext as _;
use laravel::db;
use serde::Deserialize;
use serde_json::json;

use crate::db::models::{
    QUESTION_TYPES, QuestionWithSubs, familiarity_label, pct_rounded, question_status_label,
};

#[derive(Debug, Deserialize)]
struct QuestionsFile {
    questions: Vec<RawQuestion>,
}

#[derive(Debug, Deserialize)]
struct RawQuestion {
    id: i64,
    section: String,
    title: String,
    #[serde(rename = "type")]
    question_type: String,
    volume: String,
    grind: String,
    tickets: Vec<i64>,
    structure_deducible: bool,
    source_files: Vec<String>,
    subquestions: Vec<RawSubquestion>,
}

#[derive(Debug, Deserialize)]
struct RawSubquestion {
    id: String,
    title: String,
    is_structure: bool,
}

#[derive(Debug, Deserialize)]
struct FamiliarityFile {
    subquestions: BTreeMap<String, RawFamiliarityEntry>,
}

#[derive(Debug, Deserialize)]
struct RawFamiliarityEntry {
    level: i64,
}

/// Ensures tables exist when booting directly into `serve` without running `migrate` first,
/// then seeds the catalog idempotently.
pub async fn ensure_schema_and_seed(data_dir: &Path) -> laravel::Result<()> {
    let conn = db::default_connection()?;

    if !conn.schema().has_table("questions").await? {
        create_schema_fallback(&conn).await?;
    }

    if !conn.schema().has_table("app_settings").await? {
        conn.schema()
            .create("app_settings", |table| {
                table.string("key");
                table.primary(["key"]);
                table.text("value");
                table.string("updated_at");
            })
            .await?;
    }

    if !conn.schema().has_table("tutor_memories").await? {
        conn.schema()
            .create("tutor_memories", |table| {
                table.id();
                table.string("scope").index();
                table.integer("question_id").nullable().index();
                table.string("category").index();
                table.text("content");
                table.string("created_at");
                table.string("updated_at");
            })
            .await?;
    }

    if !conn.schema().has_table("acp_message_attachments").await? {
        conn.schema()
            .create("acp_message_attachments", |table| {
                table.id();
                table.integer("message_id").index();
                table.string("filename");
                table.string("mime_type");
                table.string("original_name");
                table.integer("size_bytes");
                table.string("created_at");

                table
                    .foreign(["message_id"])
                    .references("acp_messages", ["id"])
                    .cascade_on_delete();
            })
            .await?;
    }

    let count: i64 = db::query!("SELECT COUNT(*) AS cnt FROM questions")
        .scalar()
        .await?
        .unwrap_or(0);

    if count == 0 {
        seed_from_data_dir(data_dir).await?;
    } else {
        sync_catalog_from_data_dir(data_dir).await?;
    }

    Ok(())
}

async fn create_schema_fallback(conn: &db::Connection) -> laravel::Result<()> {
    if !conn.schema().has_table("migrations").await? {
        conn.schema()
            .create("migrations", |table| {
                table.increments("id");
                table.string("migration");
                table.integer("batch");
            })
            .await?;
    }

    let mut tx = conn.begin().await?;
    if !conn.schema().has_table("questions").await? {
        tx.schema()
            .create("questions", |table| {
                table.integer("id");
                table.primary(["id"]);
                table.text("section");
                table.text("title");
                table.string("question_type").index();
                table.string("volume");
                table.string("grind").index();
                table.text("tickets_json");
                table.integer("ticket_count");
                table.boolean("structure_deducible");
                table.text("source_files_json");
            })
            .await?;
    }
    if !conn.schema().has_table("subquestions").await? {
        tx.schema()
            .create("subquestions", |table| {
                table.string("id");
                table.primary(["id"]);
                table.integer("question_id").index();
                table.integer("sort_order");
                table.integer("global_order").index();
                table.text("title");
                table.boolean("is_structure").default(false);
                table.integer("familiarity").default(0).index();
                table.integer("study_count").default(0);
                table.string("last_studied_at").nullable();
                table
                    .foreign(["question_id"])
                    .references("questions", ["id"])
                    .cascade_on_delete();
            })
            .await?;
    }
    if !conn.schema().has_table("study_events").await? {
        tx.schema()
            .create("study_events", |table| {
                table.id();
                table.integer("question_id").index();
                table.string("subquestion_id").nullable();
                table.string("event_type").index();
                table.integer("old_level").nullable();
                table.integer("new_level").nullable();
                table.string("created_at").index();
            })
            .await?;
    }
    if !conn.schema().has_table("acp_sessions").await? {
        tx.schema()
            .create("acp_sessions", |table| {
                table.string("id");
                table.primary(["id"]);
                table.integer("question_id").index();
                table.string("subquestion_id").nullable();
                table.string("mode");
                table.string("acp_session_id").nullable();
                table.string("created_at");
                table.string("updated_at");
            })
            .await?;
    }
    if !conn.schema().has_table("acp_messages").await? {
        tx.schema()
            .create("acp_messages", |table| {
                table.id();
                table.string("session_id").index();
                table.string("role");
                table.text("content");
                table.string("created_at");
                table
                    .foreign(["session_id"])
                    .references("acp_sessions", ["id"])
                    .cascade_on_delete();
            })
            .await?;
    }

    let migration_names = [
        "2026_12_10_000001_create_questions_table",
        "2026_12_10_000002_create_subquestions_table",
        "2026_12_10_000003_create_study_events_table",
        "2026_12_10_000004_create_acp_tables",
    ];
    for name in migration_names {
        let existing: i64 = db::query!(tx, "SELECT COUNT(*) AS cnt FROM migrations WHERE migration = {name}")
            .scalar()
            .await?
            .unwrap_or(0);
        if existing == 0 {
            let batch = 1i64;
            db::query!(tx, "INSERT INTO migrations (migration, batch) VALUES ({name}, {batch})")
                .insert()
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

fn load_seed_files(data_dir: &Path) -> laravel::Result<(QuestionsFile, FamiliarityFile)> {
    let q_path = data_dir.join("questions.json");
    let f_path = data_dir.join("familiarity.json");

    let q_raw = std::fs::read_to_string(&q_path)
        .with_context(|| format!("failed to read `{}`", q_path.display()))?;
    let f_raw = std::fs::read_to_string(&f_path)
        .with_context(|| format!("failed to read `{}`", f_path.display()))?;

    let questions: QuestionsFile = serde_json::from_str(&q_raw)
        .with_context(|| format!("failed to parse `{}`", q_path.display()))?;
    let familiarity: FamiliarityFile = serde_json::from_str(&f_raw)
        .with_context(|| format!("failed to parse `{}`", f_path.display()))?;

    Ok((questions, familiarity))
}

/// Synchronizes question/subquestion structure and titles from `data/questions.json`
/// into an already-seeded SQLite database while preserving existing familiarity progress.
pub async fn sync_catalog_from_data_dir(data_dir: &Path) -> laravel::Result<()> {
    let (questions_file, familiarity_file) = load_seed_files(data_dir)?;

    db::transaction(async move |tx| {
        let mut global_order: i64 = 0;

        for q in &questions_file.questions {
            let id = q.id;
            let section = q.section.as_str();
            let title = q.title.as_str();
            let question_type = q.question_type.as_str();
            let volume = q.volume.as_str();
            let grind = q.grind.as_str();
            let tickets_json = serde_json::to_string(&q.tickets)?;
            let ticket_count = q.tickets.len() as i64;
            let structure_deducible = q.structure_deducible;
            let source_files_json = serde_json::to_string(&q.source_files)?;

            db::query!(
                tx,
                "INSERT INTO questions
                 (id, section, title, question_type, volume, grind, tickets_json, ticket_count, structure_deducible, source_files_json)
                 VALUES ({id}, {section}, {title}, {question_type}, {volume}, {grind}, {tickets_json}, {ticket_count}, {structure_deducible}, {source_files_json})
                 ON CONFLICT(id) DO UPDATE SET
                   section = {section},
                   title = {title},
                   question_type = {question_type},
                   volume = {volume},
                   grind = {grind},
                   tickets_json = {tickets_json},
                   ticket_count = {ticket_count},
                   structure_deducible = {structure_deducible},
                   source_files_json = {source_files_json}"
            )
            .insert()
            .await?;

            for (idx, sub) in q.subquestions.iter().enumerate() {
                let sub_id = sub.id.as_str();
                let sort_order = idx as i64;
                let sub_title = sub.title.as_str();
                let is_structure = sub.is_structure;
                let familiarity = familiarity_file
                    .subquestions
                    .get(&sub.id)
                    .map(|e| e.level.clamp(0, 2))
                    .unwrap_or(0);

                db::query!(
                    tx,
                    "INSERT INTO subquestions
                     (id, question_id, sort_order, global_order, title, is_structure, familiarity, study_count, last_studied_at)
                     VALUES ({sub_id}, {id}, {sort_order}, {global_order}, {sub_title}, {is_structure}, {familiarity}, 0, NULL)
                     ON CONFLICT(id) DO UPDATE SET
                       question_id = {id},
                       sort_order = {sort_order},
                       global_order = {global_order},
                       title = {sub_title},
                       is_structure = {is_structure}"
                )
                .insert()
                .await?;

                global_order += 1;
            }
        }

        Ok(())
    })
    .await
}

pub async fn seed_from_data_dir(data_dir: &Path) -> laravel::Result<()> {
    let (questions_file, familiarity_file) = load_seed_files(data_dir)?;

    db::transaction(async move |tx| {
        let mut global_order: i64 = 0;

        for q in &questions_file.questions {
            let id = q.id;
            let section = q.section.as_str();
            let title = q.title.as_str();
            let question_type = q.question_type.as_str();
            let volume = q.volume.as_str();
            let grind = q.grind.as_str();
            let tickets_json = serde_json::to_string(&q.tickets)?;
            let ticket_count = q.tickets.len() as i64;
            let structure_deducible = q.structure_deducible;
            let source_files_json = serde_json::to_string(&q.source_files)?;

            db::query!(
                tx,
                "INSERT OR IGNORE INTO questions
                 (id, section, title, question_type, volume, grind, tickets_json, ticket_count, structure_deducible, source_files_json)
                 VALUES ({id}, {section}, {title}, {question_type}, {volume}, {grind}, {tickets_json}, {ticket_count}, {structure_deducible}, {source_files_json})"
            )
            .insert()
            .await?;

            for (idx, sub) in q.subquestions.iter().enumerate() {
                let sub_id = sub.id.as_str();
                let sort_order = idx as i64;
                let sub_title = sub.title.as_str();
                let is_structure = sub.is_structure;
                let familiarity = familiarity_file
                    .subquestions
                    .get(&sub.id)
                    .map(|e| e.level.clamp(0, 2))
                    .unwrap_or(0);

                db::query!(
                    tx,
                    "INSERT OR IGNORE INTO subquestions
                     (id, question_id, sort_order, global_order, title, is_structure, familiarity, study_count, last_studied_at)
                     VALUES ({sub_id}, {id}, {sort_order}, {global_order}, {sub_title}, {is_structure}, {familiarity}, 0, NULL)"
                )
                .insert()
                .await?;

                global_order += 1;
            }
        }

        Ok(())
    })
    .await
}

pub async fn reset_familiarity_from_seed(data_dir: &Path) -> laravel::Result<()> {
    let (questions_file, familiarity_file) = load_seed_files(data_dir)?;

    db::transaction(async move |tx| {
        for q in &questions_file.questions {
            for sub in &q.subquestions {
                let sub_id = sub.id.as_str();
                let level = familiarity_file
                    .subquestions
                    .get(&sub.id)
                    .map(|e| e.level.clamp(0, 2))
                    .unwrap_or(0);

                db::query!(
                    tx,
                    "UPDATE subquestions
                     SET familiarity = {level}, study_count = 0, last_studied_at = NULL
                     WHERE id = {sub_id}"
                )
                .update()
                .await?;
            }
        }

        db::query!(tx, "DELETE FROM study_events").delete().await?;
        Ok(())
    })
    .await
}

/// Exports current familiarity state in the exact schema of `data/familiarity.json`.
pub fn export_familiarity_json(questions: &[QuestionWithSubs]) -> serde_json::Value {
    let mut all_subs: Vec<(&str, i64, i64)> = Vec::new();
    for q in questions {
        for s in &q.subquestions {
            all_subs.push((s.id.as_str(), s.global_order, s.familiarity));
        }
    }
    all_subs.sort_by_key(|(_, g, _)| *g);

    let raw_code: String = all_subs
        .iter()
        .map(|(_, _, lvl)| match lvl {
            1 => '1',
            2 => '2',
            _ => '0',
        })
        .collect();

    let total_subquestions = all_subs.len();
    let surf = all_subs.iter().filter(|(_, _, l)| *l >= 1).count();
    let deep = all_subs.iter().filter(|(_, _, l)| *l == 2).count();

    let mut by_type = serde_json::Map::new();
    for t in QUESTION_TYPES {
        let subs: Vec<_> = questions
            .iter()
            .filter(|q| q.question_type == t)
            .flat_map(|q| q.subquestions.iter())
            .collect();
        let t_total = subs.len();
        let t_surf = subs.iter().filter(|s| s.familiarity >= 1).count();
        let t_deep = subs.iter().filter(|s| s.familiarity == 2).count();
        by_type.insert(
            t.to_string(),
            json!({
                "total": t_total,
                "surf": t_surf,
                "deep": t_deep,
                "surf_pct": pct_rounded(t_surf, t_total),
                "deep_pct": pct_rounded(t_deep, t_total),
            }),
        );
    }

    let mut q_map = serde_json::Map::new();
    let mut sub_map = serde_json::Map::new();
    for q in questions {
        let q_total = q.total_subs;
        let q_surf = q.surf_count;
        let q_deep = q.deep_count;
        q_map.insert(
            q.id.to_string(),
            json!({
                "status": question_status_label(q_surf, q_deep, q_total),
                "surf_count": q_surf,
                "deep_count": q_deep,
                "sub_count": q_total,
                "surf_pct": pct_rounded(q_surf, q_total),
                "deep_pct": pct_rounded(q_deep, q_total),
            }),
        );
        for s in &q.subquestions {
            sub_map.insert(
                s.id.clone(),
                json!({
                    "level": s.familiarity,
                    "label": familiarity_label(s.familiarity),
                }),
            );
        }
    }

    json!({
        "scale": {
            "0": "не знаком",
            "1": "поверхностно",
            "2": "глубоко"
        },
        "coverage": {
            "raw_code": raw_code,
            "total_subquestions": total_subquestions,
            "surf": surf,
            "deep": deep,
            "surf_pct": pct_rounded(surf, total_subquestions),
            "deep_pct": pct_rounded(deep, total_subquestions),
            "by_type": by_type,
        },
        "questions": q_map,
        "subquestions": sub_map,
    })
}
