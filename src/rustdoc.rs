use std::io::{self, IsTerminal};
use anyhow::{Context, Result, bail};
use scraper::{ElementRef, Html, Node, Selector};

use crate::spinner::Spinner;

pub const STD_BASE_URL: &str = "https://doc.rust-lang.org/stable/std/";

#[derive(Debug, Clone)]
pub struct StdItem {
    pub kind: String,
    pub name: String,
    pub path: String,
    pub href: String,
}

pub fn fetch_page(url: &str, spinner_msg: &str) -> Result<String> {
    let user_agent = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
    let spinner = Spinner::start(spinner_msg);

    let body = match ureq::get(url).header("User-Agent", user_agent).call() {
        Ok(mut resp) => resp
            .body_mut()
            .read_to_string()
            .context("Failed to read response body")?,
        Err(ureq::Error::StatusCode(404)) => {
            bail!("Page not found: {url}");
        }
        Err(err) => return Err(err).with_context(|| format!("Failed to fetch {url}")),
    };

    drop(spinner);
    Ok(body)
}

pub fn fetch_std_index() -> Result<Vec<StdItem>> {
    let html = fetch_page(
        &format!("{STD_BASE_URL}all.html"),
        "Searching std documentation...",
    )?;
    let doc = Html::parse_document(&html);
    let selector = Selector::parse("#main-content a[href]").unwrap();

    let mut items = Vec::new();
    for el in doc.select(&selector) {
        let Some(href) = el.value().attr("href") else {
            continue;
        };
        if href.starts_with('#') || href.contains("://") || href.starts_with("..") {
            continue;
        }

        let file = href.rsplit('/').next().unwrap_or(href);
        let Some(stem) = file.strip_suffix(".html") else {
            continue;
        };
        let Some((kind, item_name)) = stem.split_once('.') else {
            continue;
        };

        let label = el.text().collect::<String>().trim().to_string();
        if label.is_empty() {
            continue;
        }

        let path = if matches!(kind, "primitive" | "keyword") {
            label
        } else {
            format!("std::{label}")
        };

        items.push(StdItem {
            kind: kind.to_string(),
            name: item_name.to_string(),
            path,
            href: href.to_string(),
        });
    }

    Ok(items)
}

pub fn search_items<'a>(
    items: &'a [StdItem],
    query: &str,
    kind_filter: Option<&str>,
) -> Vec<&'a StdItem> {
    let q = query.trim().to_lowercase();
    let tokens: Vec<&str> = q.split_whitespace().collect();

    let mut scored: Vec<(u8, usize, &StdItem)> = items
        .iter()
        .filter(|item| kind_filter.is_none_or(|k| item.kind == k))
        .filter_map(|item| {
            let name_lc = item.name.to_lowercase();
            let path_lc = item.path.to_lowercase();

            let rank = if name_lc == q
                || path_lc == q
                || path_lc.ends_with(&format!("::{q}"))
            {
                0
            } else if name_lc.starts_with(&q) {
                1
            } else if name_lc.contains(&q) {
                2
            } else if path_lc.contains(&q)
                || (!tokens.is_empty() && tokens.iter().all(|t| path_lc.contains(t)))
            {
                3
            } else {
                return None;
            };

            Some((rank, item.path.len(), item))
        })
        .collect();

    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.path.cmp(&b.2.path)));
    scored.into_iter().map(|(_, _, item)| item).collect()
}

pub fn resolve_std_url(base_href: &str, relative: &str) -> String {
    if relative.starts_with("http://") || relative.starts_with("https://") {
        return relative.to_string();
    }

    let mut parts: Vec<&str> = base_href.split('/').collect();
    parts.pop(); // drop filename

    for seg in relative.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }

    format!("{STD_BASE_URL}{}", parts.join("/"))
}

pub fn format_docblocks<'a>(elements: impl IntoIterator<Item = ElementRef<'a>>) -> String {
    let mut out = String::new();
    let use_color = io::stdout().is_terminal();

    for el in elements {
        render_prose_node(el, &mut out, use_color, 0);
    }

    wrap_text(out.trim(), wrap_width())
}

pub fn wrap_width() -> usize {
    if let Some((terminal_size::Width(w), _)) = terminal_size::terminal_size() {
        (w as usize).saturating_sub(2).clamp(30, 90)
    } else if let Ok(cols) = std::env::var("COLUMNS") {
        cols.parse::<usize>()
            .unwrap_or(88)
            .saturating_sub(2)
            .clamp(30, 90)
    } else {
        88
    }
}

pub fn wrap_text(text: &str, max_width: usize) -> String {
    let mut out = String::new();

    for (line_idx, line) in text.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }

        if line.trim().is_empty() || is_code_line(line) {
            out.push_str(line);
            continue;
        }

        wrap_prose_line(line, max_width, &mut out);
    }

    out
}

fn is_code_line(line: &str) -> bool {
    let stripped = strip_ansi(line);
    let trimmed = stripped.trim_start();
    trimmed.starts_with('│')
        || trimmed.starts_with("[compile_fail]")
        || trimmed.starts_with("[should_panic]")
        || trimmed.starts_with("[ignored]")
}

fn wrap_prose_line(line: &str, max_width: usize, out: &mut String) {
    let (first_prefix, cont_prefix, body) = if let Some(idx) = line.find("• ") {
        if line[..idx].chars().all(|c| c == ' ') {
            let full_prefix = &line[..idx + "• ".len()];
            let indent = " ".repeat(visible_len(full_prefix));
            (full_prefix, indent, &line[idx + "• ".len()..])
        } else {
            ("", String::new(), line)
        }
    } else {
        ("", String::new(), line)
    };

    out.push_str(first_prefix);
    let mut cur_len = visible_len(first_prefix);
    let cont_len = visible_len(&cont_prefix);
    let mut line_has_word = false;
    let mut active_ansi: Option<String> = None;

    for word in body.split(' ').filter(|w| !w.is_empty()) {
        let mut next_ansi = active_ansi.clone();
        let word_len = measure_word_and_ansi(word, &mut next_ansi);
        let needed = if line_has_word { 1 + word_len } else { word_len };

        if line_has_word && cur_len + needed > max_width {
            if active_ansi.is_some() {
                out.push_str("\x1b[0m");
            }
            out.push('\n');
            out.push_str(&cont_prefix);
            if let Some(code) = &active_ansi {
                out.push_str(code);
            }
            cur_len = cont_len;
            line_has_word = false;
        }

        if line_has_word {
            out.push(' ');
            cur_len += 1;
        }

        out.push_str(word);
        cur_len += word_len;
        line_has_word = true;
        active_ansi = next_ansi;
    }
}

fn visible_len(s: &str) -> usize {
    measure_word_and_ansi(s, &mut None)
}

fn measure_word_and_ansi(word: &str, active_ansi: &mut Option<String>) -> usize {
    let mut vis_len = 0usize;
    let mut chars = word.char_indices().peekable();

    while let Some((start, ch)) = chars.next() {
        if ch == '\x1b' && chars.peek().is_some_and(|&(_, next)| next == '[') {
            chars.next();
            let mut end = start + 2;
            for (idx, c) in chars.by_ref() {
                end = idx + c.len_utf8();
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
            let seq = &word[start..end];
            if seq == "\x1b[0m" {
                *active_ansi = None;
            } else {
                *active_ansi = Some(seq.to_string());
            }
        } else {
            vis_len += 1;
        }
    }

    vis_len
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }

    out
}

fn render_prose_node(el: ElementRef<'_>, out: &mut String, use_color: bool, list_depth: usize) {
    for child in el.children() {
        match child.value() {
            Node::Text(text) => push_collapsed_prose(out, text),
            Node::Element(tag) => {
                let name = tag.name();
                let classes = tag.attr("class").unwrap_or("");

                if has_class(classes, "doc-anchor")
                    || has_class(classes, "tooltip")
                    || has_class(classes, "hidden")
                    || name == "button"
                {
                    continue;
                }

                if name == "div" && has_class(classes, "example-wrap") {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        let pre_sel = Selector::parse("pre").unwrap();
                        if let Some(pre) = child_el.select(&pre_sel).next() {
                            render_code_block(pre, classes, out, use_color);
                        }
                    }
                    continue;
                }

                if name == "pre" {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        render_code_block(child_el, classes, out, use_color);
                    }
                    continue;
                }

                if name == "br" {
                    trim_trailing_spaces(out);
                    out.push('\n');
                    continue;
                }

                if name == "sup" {
                    out.push('^');
                }

                let Some(child_el) = ElementRef::wrap(child) else {
                    continue;
                };

                match name {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        ensure_blank_line(out);
                        if use_color {
                            out.push_str("\x1b[1m");
                        }
                        render_prose_node(child_el, out, use_color, list_depth);
                        trim_trailing_spaces(out);
                        if use_color {
                            out.push_str("\x1b[0m");
                        }
                        ensure_blank_line(out);
                    }
                    "p" | "blockquote" => {
                        let after_bullet = out.ends_with("• ");
                        if !after_bullet {
                            if list_depth > 0 {
                                ensure_newline(out);
                            } else {
                                ensure_blank_line(out);
                            }
                        }
                        render_prose_node(child_el, out, use_color, list_depth);
                        if list_depth > 0 {
                            ensure_newline(out);
                        } else {
                            ensure_blank_line(out);
                        }
                    }
                    "ul" | "ol" => {
                        if list_depth == 0 {
                            ensure_blank_line(out);
                        } else {
                            ensure_newline(out);
                        }
                        render_prose_node(child_el, out, use_color, list_depth + 1);
                        if list_depth == 0 {
                            ensure_blank_line(out);
                        } else {
                            ensure_newline(out);
                        }
                    }
                    "li" => {
                        ensure_newline(out);
                        for _ in 0..list_depth {
                            out.push_str("  ");
                        }
                        out.push_str("• ");
                        render_prose_node(child_el, out, use_color, list_depth);
                        ensure_newline(out);
                    }
                    "code" => {
                        if use_color {
                            out.push_str("\x1b[36m`");
                        } else {
                            out.push('`');
                        }
                        render_prose_node(child_el, out, use_color, list_depth);
                        if use_color {
                            out.push_str("`\x1b[0m");
                        } else {
                            out.push('`');
                        }
                    }
                    _ => render_prose_node(child_el, out, use_color, list_depth),
                }
            }
            _ => {}
        }
    }
}

fn render_code_block(pre: ElementRef<'_>, wrap_classes: &str, out: &mut String, use_color: bool) {
    let mut code_buf = String::new();
    render_code_node(pre, &mut code_buf, None, use_color);

    let mut lines: Vec<&str> = code_buf.lines().collect();
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }

    if lines.is_empty() {
        return;
    }

    ensure_blank_line(out);

    let (badge, border_color) = if has_class(wrap_classes, "compile_fail") {
        (Some("[compile_fail]"), "\x1b[31m")
    } else if has_class(wrap_classes, "should_panic") {
        (Some("[should_panic]"), "\x1b[31m")
    } else if has_class(wrap_classes, "ignore") {
        (Some("[ignored]"), "\x1b[33m")
    } else {
        (None, "\x1b[2;36m")
    };

    let gutter = if use_color {
        format!("  {border_color}│\x1b[0m ")
    } else {
        "  │ ".to_string()
    };

    if let Some(label) = badge {
        if use_color {
            out.push_str(&format!("  {border_color}{label}\x1b[0m\n"));
        } else {
            out.push_str(&format!("  {label}\n"));
        }
    }

    for line in lines {
        out.push_str(&gutter);
        out.push_str(line);
        out.push('\n');
    }

    ensure_blank_line(out);
}

fn render_code_node(
    el: ElementRef<'_>,
    buf: &mut String,
    active_ansi: Option<&'static str>,
    use_color: bool,
) {
    for child in el.children() {
        match child.value() {
            Node::Text(text) => {
                for (idx, part) in text.split('\n').enumerate() {
                    if idx > 0 {
                        if use_color && active_ansi.is_some() {
                            buf.push_str("\x1b[0m");
                        }
                        buf.push('\n');
                        if use_color {
                            if let Some(code) = active_ansi {
                                buf.push_str(code);
                            }
                        }
                    }
                    buf.push_str(part);
                }
            }
            Node::Element(tag) => {
                let classes = tag.attr("class").unwrap_or("");
                if has_class(classes, "tooltip") || has_class(classes, "hidden") {
                    continue;
                }

                let Some(child_el) = ElementRef::wrap(child) else {
                    continue;
                };

                let next_ansi = span_ansi(classes).or(active_ansi);
                if use_color && next_ansi != active_ansi {
                    if active_ansi.is_some() {
                        buf.push_str("\x1b[0m");
                    }
                    if let Some(code) = next_ansi {
                        buf.push_str(code);
                    }
                }

                render_code_node(child_el, buf, next_ansi, use_color);

                if use_color && next_ansi != active_ansi {
                    if next_ansi.is_some() {
                        buf.push_str("\x1b[0m");
                    }
                    if let Some(code) = active_ansi {
                        buf.push_str(code);
                    }
                }
            }
            _ => {}
        }
    }
}

fn span_ansi(classes: &str) -> Option<&'static str> {
    for cls in classes.split_whitespace() {
        return Some(match cls {
            "comment" => "\x1b[90m",
            "kw" | "kw-2" => "\x1b[35m",
            "string" => "\x1b[32m",
            "number" | "bool-val" => "\x1b[33m",
            "macro" => "\x1b[36m",
            "prelude-ty" | "prelude-val" | "self" | "lifetime" => "\x1b[34m",
            "attribute" => "\x1b[2;33m",
            _ => continue,
        });
    }
    None
}

fn has_class(classes: &str, target: &str) -> bool {
    classes.split_whitespace().any(|c| c == target)
}

fn push_collapsed_prose(out: &mut String, text: &str) {
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' || ch == ' ' {
            if !out.is_empty() && !out.ends_with(' ') && !out.ends_with('\n') {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
}

fn trim_trailing_spaces(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
}

fn ensure_newline(out: &mut String) {
    trim_trailing_spaces(out);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn ensure_blank_line(out: &mut String) {
    trim_trailing_spaces(out);
    if out.is_empty() {
        return;
    }
    if !out.ends_with('\n') {
        out.push_str("\n\n");
    } else if !out.ends_with("\n\n") {
        out.push('\n');
    }
}
