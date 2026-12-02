use anyhow::{Result, bail};
use clap::Args;
use regex::RegexBuilder;
use scraper::{Html, Selector};
use serde_json::Value;

use crate::rustdoc::{STD_BASE_URL, fetch_page, fetch_std_index, resolve_std_url, search_items};

#[derive(Args)]
pub struct TraitArgs {
    /// Name (or path) of the stdlib trait to inspect
    pub trait_name: String,
}

pub fn run(args: TraitArgs) -> Result<()> {
    let items = fetch_std_index()?;
    let matches = search_items(&items, &args.trait_name, Some("trait"));

    let Some(selected) = matches.first() else {
        bail!(
            "Seems like we couldn't find trait '{}'. Did you misspell it?",
            args.trait_name
        );
    };

    let url = format!("{STD_BASE_URL}{}", selected.href);
    let html = fetch_page(&url, &format!("Fetching {}...", selected.path))?;
    let doc = Html::parse_document(&html);

    let header_sel = Selector::parse("h3.code-header").unwrap();
    let mut headers: Vec<String> = doc
        .select(&header_sel)
        .map(|el| normalize_header(&el.text().collect::<String>()))
        .filter(|s| !s.is_empty())
        .collect();

    // Rustdoc may also load implementors asynchronously from `trait.impl/...js`
    let script_sel = Selector::parse("script[src*='trait.impl/']").unwrap();
    for script in doc.select(&script_sel) {
        if let Some(src) = script.value().attr("src") {
            let js_url = resolve_std_url(&selected.href, src);
            if let Ok(js_body) = fetch_page(&js_url, &format!("Loading implementors for {}...", selected.name)) {
                headers.extend(extract_implementor_headers(&js_body, &header_sel));
            }
        }
    }

    if headers.is_empty() {
        println!("No implementors found on {}", url);
        return Ok(());
    }

    let trait_re = RegexBuilder::new(&regex::escape(&selected.name))
        .case_insensitive(true)
        .build()?;
    let where_re = regex::Regex::new(r"where\b.*")?;

    const YELLOW: &str = "\x1b[93m";
    const GREEN: &str = "\x1b[92m";
    const RESET: &str = "\x1b[0m";

    for line in headers {
        let highlighted = where_re.replace_all(&line, |caps: &regex::Captures<'_>| {
            format!("{GREEN}{}{RESET}", &caps[0])
        });
        let highlighted = trait_re.replace_all(&highlighted, |caps: &regex::Captures<'_>| {
            format!("{YELLOW}{}{RESET}", &caps[0])
        });
        println!("{highlighted}");
    }

    Ok(())
}

fn normalize_header(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_implementor_headers(js: &str, header_sel: &Selector) -> Vec<String> {
    let Some(idx) = js.find("Object.fromEntries(") else {
        return Vec::new();
    };
    let rest = &js[idx + "Object.fromEntries(".len()..];
    let Some(arr_start) = rest.find('[') else {
        return Vec::new();
    };
    let Some(json_slice) = extract_json_array(rest, arr_start) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(json_slice) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    collect_headers_from_json(&val, header_sel, &mut out);
    out
}

fn collect_headers_from_json(val: &Value, header_sel: &Selector, out: &mut Vec<String>) {
    match val {
        Value::String(s) if s.contains("code-header") => {
            let frag = Html::parse_fragment(s);
            for el in frag.select(header_sel) {
                let text = normalize_header(&el.text().collect::<String>());
                if !text.is_empty() {
                    out.push(text);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_headers_from_json(item, header_sel, out);
            }
        }
        _ => {}
    }
}

fn extract_json_array(js: &str, start_bracket: usize) -> Option<&str> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escape = false;

    for (offset, b) in js.as_bytes()[start_bracket..].iter().enumerate() {
        if in_string {
            if escape {
                escape = false;
            } else if *b == b'\\' {
                escape = true;
            } else if *b == b'"' {
                in_string = false;
            }
            continue;
        }

        match *b {
            b'"' => in_string = true,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&js[start_bracket..=start_bracket + offset]);
                }
            }
            _ => {}
        }
    }
    None
}
