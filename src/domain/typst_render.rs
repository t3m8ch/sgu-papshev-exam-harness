use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

static RE_INCLUDE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^#include\s+"([^"]+)"\s*$"#).expect("valid regex"));
static RE_IMPORT_NOTATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^#import\s+"([^"]+)"\s*:\s*([a-zA-Z0-9_-]+)\s*$"#).expect("valid regex")
});
static RE_ACTIVITY_CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^#activity-diagram-notation\("#).expect("valid regex"));
static RE_IMAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"#?image\(\s*"([^"]+)"[^)]*\)"#).expect("valid regex"));
static RE_CAPTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"caption:\s*\[([^\]]+)\]"#).expect("valid regex"));
static RE_UNDERLINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"#underline\[([^\]]+)\]"#).expect("valid regex"));
static RE_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"`([^`]+)`"#).expect("valid regex"));
static RE_BOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\*([^*\n]+)\*"#).expect("valid regex"));
static RE_ITALIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(^|[\s(])_([^_\n]+)_"#).expect("valid regex"));

pub fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn resolve_source_path(source_file: &str, base_path: &Path) -> Option<PathBuf> {
    let rel = Path::new(source_file);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(base_path.join(rel))
}

fn strip_typst_let_wrapper(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let first_non_empty = lines.iter().position(|l| !l.trim().is_empty());
    let last_non_empty = lines.iter().rposition(|l| !l.trim().is_empty());

    if let (Some(first), Some(last)) = (first_non_empty, last_non_empty) {
        let first_trimmed = lines[first].trim();
        let last_trimmed = lines[last].trim();
        if first < last
            && first_trimmed.starts_with("#let ")
            && first_trimmed.ends_with("= [")
            && last_trimmed == "]"
        {
            return lines[first + 1..last].join("\n");
        }
    }

    raw.to_string()
}

fn expand_typst_includes(path: &Path, visited: &mut HashSet<PathBuf>, depth: usize) -> String {
    if depth > 4 || !visited.insert(path.to_path_buf()) {
        return String::new();
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let unwrapped = strip_typst_let_wrapper(&raw);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut out = String::new();

    for line in unwrapped.lines() {
        let trimmed = line.trim();
        if let Some(caps) = RE_INCLUDE.captures(trimmed) {
            let target = parent.join(&caps[1]);
            out.push_str(&expand_typst_includes(&target, visited, depth + 1));
            out.push('\n');
        } else if RE_IMPORT_NOTATION.is_match(trimmed) {
            // Skip import line; call line below will inline activity-diagram.typ
            continue;
        } else if RE_ACTIVITY_CALL.is_match(trimmed) {
            let target = parent.join("activity-diagram.typ");
            if let Ok(act_raw) = std::fs::read_to_string(&target) {
                out.push_str(&strip_typst_let_wrapper(&act_raw));
                out.push('\n');
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }

    out
}

fn is_numbered_ticket_file(source_file: &str) -> bool {
    Path::new(source_file)
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit()))
}

fn normalize_heading_tokens(text: &str) -> Vec<String> {
    let lowered = text.to_lowercase().replace('ё', "е");
    let cleaned: String = lowered
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    cleaned
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn score_heading_match(question_title: &str, heading: &str) -> usize {
    let q_tokens = normalize_heading_tokens(question_title);
    let h_tokens = normalize_heading_tokens(heading);
    if q_tokens.is_empty() || h_tokens.is_empty() {
        return 0;
    }

    let q_norm = q_tokens.join(" ");
    let h_norm = h_tokens.join(" ");
    if q_norm == h_norm {
        return 10_000;
    }

    let q_set: HashSet<&str> = q_tokens.iter().map(String::as_str).collect();
    let h_set: HashSet<&str> = h_tokens.iter().map(String::as_str).collect();
    let shared = q_set.intersection(&h_set).count();

    if q_norm.contains(&h_norm) || h_norm.contains(&q_norm) {
        return 5_000 + shared * 100;
    }

    let union = q_set.union(&h_set).count().max(1);
    (shared * 1_000) / union
}

struct TypstSection {
    heading: String,
    content: String,
}

fn split_top_level_sections(expanded: &str) -> Vec<TypstSection> {
    let mut sections: Vec<TypstSection> = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut current_lines: Vec<&str> = Vec::new();
    let mut in_code_block = false;

    for line in expanded.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
        }
        if !in_code_block {
            if let Some(heading) = trimmed.strip_prefix("== ") {
                if let Some(prev_heading) = current_heading.take() {
                    sections.push(TypstSection {
                        heading: prev_heading,
                        content: current_lines.join("\n"),
                    });
                    current_lines.clear();
                }
                current_heading = Some(heading.trim().to_string());
                current_lines.push(line);
                continue;
            }
        }
        if current_heading.is_some() {
            current_lines.push(line);
        }
    }

    if let Some(heading) = current_heading {
        sections.push(TypstSection {
            heading,
            content: current_lines.join("\n"),
        });
    }

    sections
}

fn extract_matching_section(expanded: &str, question_title: &str) -> String {
    if question_title.trim().is_empty() {
        return expanded.to_string();
    }
    let sections = split_top_level_sections(expanded);
    if sections.len() <= 1 {
        return expanded.to_string();
    }
    sections
        .into_iter()
        .max_by_key(|sec| score_heading_match(question_title, &sec.heading))
        .map(|sec| sec.content)
        .unwrap_or_else(|| expanded.to_string())
}

fn load_question_typst_source(
    question_title: &str,
    source_files: &[String],
    base_path: &Path,
) -> String {
    // Shared diagram questions (e.g. seq-diagram.typ, use-case-diagram.typ, activity-diagram.typ)
    // list their dedicated standalone file alongside numbered ticket files that include it.
    // Prefer the standalone file(s) so sibling questions from those tickets are never leaked.
    let standalone_files: Vec<&String> = source_files
        .iter()
        .filter(|f| !is_numbered_ticket_file(f))
        .collect();

    let mut visited = HashSet::new();
    if !standalone_files.is_empty() {
        let mut combined = String::new();
        for file in standalone_files {
            if let Some(full) = resolve_source_path(file, base_path) {
                combined.push_str(&expand_typst_includes(&full, &mut visited, 0));
                combined.push('\n');
            }
        }
        let has_top_heading = !split_top_level_sections(&combined).is_empty();
        if !combined.trim().is_empty() && !has_top_heading && !question_title.trim().is_empty() {
            return format!("== {}\n\n{}", question_title.trim(), combined);
        }
        return combined;
    }

    let mut combined = String::new();
    for file in source_files {
        if let Some(full) = resolve_source_path(file, base_path) {
            let expanded = expand_typst_includes(&full, &mut visited, 0);
            let extracted = extract_matching_section(&expanded, question_title);
            combined.push_str(&extracted);
            combined.push('\n');
        }
    }
    combined
}

fn extract_image_filename(raw_path: &str) -> Option<String> {
    let fname = Path::new(raw_path).file_name()?.to_str()?;
    if fname.is_empty() || fname.contains('/') || fname.contains('\\') || fname.contains("..") {
        return None;
    }
    Some(fname.to_string())
}

fn format_inline(raw: &str) -> String {
    let mut text = raw
        .replace("---", "—")
        .replace("\\~", "~")
        .replace("#ref(label-text)", "схему выше");
    text = text.replace("#quote[", "").trim_end_matches(']').to_string();

    // Tokenize inline code spans first so emphasis isn't applied inside code
    let mut segments: Vec<String> = Vec::new();
    let mut last = 0;
    for m in RE_CODE.find_iter(&text) {
        let before = &text[last..m.start()];
        segments.push(format_inline_non_code(before));
        let inner = RE_CODE
            .captures(m.as_str())
            .map(|c| c[1].to_string())
            .unwrap_or_default();
        segments.push(format!("<code>{}</code>", html_escape(&inner)));
        last = m.end();
    }
    segments.push(format_inline_non_code(&text[last..]));
    segments.concat()
}

fn format_inline_non_code(raw: &str) -> String {
    // Handle #underline[...] before HTML escaping via placeholders
    let mut s = raw.to_string();
    let mut underlines: Vec<String> = Vec::new();
    while let Some(caps) = RE_UNDERLINE.captures(&s) {
        let full = caps.get(0).unwrap();
        let inner = caps[1].to_string();
        let idx = underlines.len();
        underlines.push(inner);
        s.replace_range(full.range(), &format!("\x01U{idx}\x02"));
    }

    let mut bolds: Vec<String> = Vec::new();
    while let Some(caps) = RE_BOLD.captures(&s) {
        let full = caps.get(0).unwrap();
        let inner = caps[1].to_string();
        let idx = bolds.len();
        bolds.push(inner);
        s.replace_range(full.range(), &format!("\x01B{idx}\x02"));
    }

    let mut italics: Vec<String> = Vec::new();
    while let Some(caps) = RE_ITALIC.captures(&s) {
        let full = caps.get(0).unwrap();
        let prefix = caps[1].to_string();
        let inner = caps[2].to_string();
        let idx = italics.len();
        italics.push(inner);
        s.replace_range(full.range(), &format!("{prefix}\x01I{idx}\x02"));
    }

    let mut escaped = html_escape(&s);
    for (idx, val) in italics.iter().enumerate() {
        escaped = escaped.replace(
            &format!("\x01I{idx}\x02"),
            &format!("<em>{}</em>", html_escape(val)),
        );
    }
    for (idx, val) in bolds.iter().enumerate() {
        escaped = escaped.replace(
            &format!("\x01B{idx}\x02"),
            &format!("<strong>{}</strong>", html_escape(val)),
        );
    }
    for (idx, val) in underlines.iter().enumerate() {
        escaped = escaped.replace(
            &format!("\x01U{idx}\x02"),
            &format!("<u>{}</u>", html_escape(val)),
        );
    }
    escaped
}

fn should_skip_layout_line(trimmed: &str) -> bool {
    trimmed.starts_with("#pagebreak")
        || trimmed.starts_with("#grid(")
        || trimmed.starts_with("#figure(")
        || trimmed.starts_with("#table(")
        || trimmed.starts_with("#align(")
        || trimmed.starts_with("#place(")
        || trimmed.starts_with("#set ")
        || trimmed.starts_with("#block[")
        || trimmed.starts_with(") #")
        || trimmed.starts_with("columns:")
        || trimmed.starts_with("column-gutter:")
        || trimmed.starts_with("row-gutter:")
        || trimmed.starts_with("align:")
        || trimmed.starts_with("inset:")
        || trimmed.starts_with("stroke:")
        || trimmed == ")"
        || trimmed == "),"
        || trimmed == "]"
        || trimmed == "],"
        || trimmed == "["
        || trimmed.starts_with("figure(")
}

fn collapse_multiline_image_calls(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_code_block = false;
    let mut image_buf: Option<String> = None;

    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if let Some(buf) = image_buf.take() {
                out.push_str(&buf);
                out.push('\n');
            }
            in_code_block = !in_code_block;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_code_block {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if let Some(ref mut buf) = image_buf {
            buf.push(' ');
            buf.push_str(trimmed);
            if trimmed.contains(')') {
                out.push_str(buf);
                out.push('\n');
                image_buf = None;
            }
            continue;
        }
        if (trimmed == "image(" || trimmed == "#image(") && !trimmed.contains(')') {
            image_buf = Some(trimmed.to_string());
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }

    if let Some(buf) = image_buf {
        out.push_str(&buf);
        out.push('\n');
    }
    out
}

fn render_code_block(lang: &str, lines: &[String]) -> String {
    // Strip common leading indentation (e.g. if a code fence lived inside a `#block[...]`)
    let min_indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);

    let dedented: String = lines
        .iter()
        .map(|l| {
            if l.len() >= min_indent && l.as_bytes()[..min_indent].iter().all(|&b| b == b' ') {
                &l[min_indent..]
            } else {
                l.as_str()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let escaped_code = html_escape(&dedented);
    let clean_lang = lang
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect::<String>();

    let header = if clean_lang.is_empty() {
        String::new()
    } else {
        format!(
            "<div class=\"typst-code-header\"><span>{}</span></div>",
            html_escape(&clean_lang)
        )
    };
    let class_attr = if clean_lang.is_empty() {
        String::new()
    } else if clean_lang.eq_ignore_ascii_case("text") {
        " class=\"language-plaintext\"".to_string()
    } else {
        format!(" class=\"language-{clean_lang}\"")
    };

    format!(
        "<div class=\"typst-code-wrap\">{header}<pre class=\"typst-code\"><code{class_attr}>{escaped_code}</code></pre></div>\n"
    )
}

pub fn render_typst_to_html(typst_src: &str) -> String {
    let mut html = String::new();
    let mut in_ul = false;
    let mut in_ol = false;
    let mut in_code_block = false;
    let mut code_lang = String::new();
    let mut code_lines: Vec<String> = Vec::new();
    let mut para_buf: Vec<String> = Vec::new();
    let mut def_buf: Option<(String, Vec<String>)> = None;
    let mut last_caption: Option<String> = None;

    let flush_para = |buf: &mut Vec<String>, out: &mut String| {
        if !buf.is_empty() {
            let joined = buf.join(" ");
            out.push_str("<p>");
            out.push_str(&format_inline(&joined));
            out.push_str("</p>\n");
            buf.clear();
        }
    };

    let flush_def = |def: &mut Option<(String, Vec<String>)>, out: &mut String| {
        if let Some((term, parts)) = def.take() {
            let body = parts.join(" ");
            out.push_str("<div class=\"typst-def\"><strong>");
            out.push_str(&format_inline(&term));
            out.push_str("</strong> — ");
            out.push_str(&format_inline(&body));
            out.push_str("</div>\n");
        }
    };

    let close_lists = |ul: &mut bool, ol: &mut bool, out: &mut String| {
        if *ul {
            out.push_str("</ul>\n");
            *ul = false;
        }
        if *ol {
            out.push_str("</ol>\n");
            *ol = false;
        }
    };

    let preprocessed = collapse_multiline_image_calls(typst_src);
    for raw_line in preprocessed.lines() {
        let trimmed = raw_line.trim();

        // Fenced code blocks (` ```lang ` ... ` ``` `)
        if let Some(after_fence) = trimmed.strip_prefix("```") {
            if in_code_block {
                html.push_str(&render_code_block(&code_lang, &code_lines));
                code_lines.clear();
                code_lang.clear();
                in_code_block = false;
            } else {
                flush_para(&mut para_buf, &mut html);
                flush_def(&mut def_buf, &mut html);
                close_lists(&mut in_ul, &mut in_ol, &mut html);
                code_lang = after_fence.trim().to_string();
                code_lines.clear();
                in_code_block = true;
            }
            continue;
        }

        if in_code_block {
            code_lines.push(raw_line.to_string());
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            continue;
        }

        if let Some(caps) = RE_CAPTION.captures(trimmed) {
            last_caption = Some(caps[1].to_string());
            continue;
        }

        if RE_IMAGE.is_match(trimmed) {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            for caps in RE_IMAGE.captures_iter(trimmed) {
                if let Some(fname) = extract_image_filename(&caps[1]) {
                    let escaped_fname = html_escape(&fname);
                    html.push_str("<figure>");
                    html.push_str(&format!(
                        r#"<img src="/ticket-images/{escaped_fname}" alt="{escaped_fname}" loading="lazy" class="ticket-diagram" onclick="openDiagramModal(this.src)" />"#
                    ));
                    if let Some(cap) = last_caption.take() {
                        html.push_str(&format!(
                            "<figcaption class=\"text-sm opacity-70 text-center mt-2.5\">{}</figcaption>",
                            format_inline(&cap)
                        ));
                    }
                    html.push_str("</figure>\n");
                }
            }
            continue;
        }

        if should_skip_layout_line(trimmed) {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            continue;
        }

        // Typst definition list: `/ Term: description`
        if let Some(rest) = trimmed.strip_prefix("/ ") {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            if let Some((term, desc)) = rest.split_once(':') {
                let mut parts = Vec::new();
                let d = desc.trim();
                if !d.is_empty() {
                    parts.push(d.to_string());
                }
                def_buf = Some((term.trim().to_string(), parts));
                continue;
            }
        }

        // Headings
        if let Some(rest) = trimmed.strip_prefix("==== ") {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            html.push_str(&format!("<h5>{}</h5>\n", format_inline(rest)));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("=== ") {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            html.push_str(&format!("<h4>{}</h4>\n", format_inline(rest)));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("== ") {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            html.push_str(&format!("<h3>{}</h3>\n", format_inline(rest)));
            continue;
        }

        // Lists
        if let Some(rest) = trimmed.strip_prefix("- ") {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            if in_ol {
                html.push_str("</ol>\n");
                in_ol = false;
            }
            if !in_ul {
                html.push_str("<ul>\n");
                in_ul = true;
            }
            html.push_str(&format!("<li>{}</li>\n", format_inline(rest)));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("+ ") {
            flush_para(&mut para_buf, &mut html);
            flush_def(&mut def_buf, &mut html);
            if in_ul {
                html.push_str("</ul>\n");
                in_ul = false;
            }
            if !in_ol {
                html.push_str("<ol class=\"list-decimal pl-6 mb-4\">\n");
                in_ol = true;
            }
            html.push_str(&format!("<li>{}</li>\n", format_inline(rest)));
            continue;
        }

        // Continuation of definition or paragraph / grid text `[...],`
        let cleaned = trimmed
            .trim_start_matches('[')
            .trim_end_matches("],")
            .trim_end_matches(']');
        if !cleaned.is_empty() {
            if let Some((_, ref mut parts)) = def_buf {
                parts.push(cleaned.to_string());
            } else {
                para_buf.push(cleaned.to_string());
            }
        }
    }

    if in_code_block {
        html.push_str(&render_code_block(&code_lang, &code_lines));
    }
    flush_para(&mut para_buf, &mut html);
    flush_def(&mut def_buf, &mut html);
    close_lists(&mut in_ul, &mut in_ol, &mut html);
    html
}

pub fn render_question_notes(
    question_title: &str,
    source_files: &[String],
    base_path: &Path,
) -> String {
    let combined = load_question_typst_source(question_title, source_files, base_path);
    if combined.trim().is_empty() {
        return "<p class=\"opacity-60\">Исходный конспект для этого вопроса не найден.</p>"
            .to_string();
    }
    render_typst_to_html(&combined)
}

pub fn extract_question_notes_text(
    question_title: &str,
    source_files: &[String],
    base_path: &Path,
) -> String {
    let combined = load_question_typst_source(question_title, source_files, base_path);
    combined
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.starts_with("#pagebreak")
                && !t.starts_with("#grid")
                && !t.starts_with("#align")
                && !t.starts_with("#place(")
                && !t.starts_with("#set ")
                && !t.starts_with(") #")
        })
        .map(|l| l.replace("#ref(label-text)", "схему выше"))
        .collect::<Vec<_>>()
        .join("\n")
}
