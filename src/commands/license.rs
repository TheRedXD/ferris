use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use regex::{NoExpand, RegexBuilder};
use serde::Deserialize;

use scraper::{Html, Selector};
use crate::rustdoc::{wrap_text, wrap_width};
use std::io::{self, IsTerminal};

use crate::spinner::Spinner;

const SPDX_LIST_URL: &str = "https://spdx.org/licenses/licenses.json";

#[derive(Args)]
pub struct LicenseArgs {
    #[command(subcommand)]
    pub action: LicenseAction,
}

#[derive(Subcommand)]
pub enum LicenseAction {
    /// Browse common open-source licenses with plain-English summaries (choosealicense.com)
    Common(CommonArgs),

    /// Show summary, permissions, conditions, and limitations for a license (GitHub)
    Info(InfoArgs),
    
    /// List or search available SPDX open-source licenses
    List(ListArgs),

    /// Preview a license in the terminal
    Show(ShowArgs),

    /// Write a LICENSE file (supports multiple IDs for dual-licensing)
    Use(UseArgs),
}

#[derive(Args)]
pub struct CommonArgs {
    /// Optional filter (e.g. `permissive`, `copyleft`, `mit`, `gpl`)
    pub query: Option<String>,
}

#[derive(Args)]
pub struct InfoArgs {
    /// License ID or shorthand (e.g. `mit`, `apache2`, `gpl3`, `bsd3`)
    pub license: String,
}

#[derive(Args)]
pub struct ListArgs {
    /// Optional search term (e.g. `apache`, `gpl`, `bsd`)
    pub query: Option<String>,

    /// Only show OSI-approved licenses
    #[arg(long)]
    pub osi: bool,

    /// Include deprecated SPDX license IDs
    #[arg(long)]
    pub all: bool,
}

#[derive(Args)]
pub struct ShowArgs {
    /// SPDX license ID or shorthand (e.g. `MIT`, `apache2`, `gpl3`)
    pub license: String,

    /// Copyright holder name (defaults to `git config user.name`)
    #[arg(short, long)]
    pub author: Option<String>,

    /// Copyright year (defaults to current year)
    #[arg(short, long)]
    pub year: Option<i64>,

    /// Print the raw template without filling year/author placeholders
    #[arg(long)]
    pub raw: bool,
}

#[derive(Args)]
pub struct UseArgs {
    /// One or more license IDs (e.g. `mit`, or `mit apache2` for dual-licensing)
    #[arg(required = true)]
    pub licenses: Vec<String>,

    /// Output file path (only for a single license; defaults to `LICENSE`)
    #[arg(short, long)]
    pub out: Option<PathBuf>,

    /// Copyright holder name (defaults to `git config user.name`)
    #[arg(short, long)]
    pub author: Option<String>,

    /// Copyright year (defaults to current year)
    #[arg(short, long)]
    pub year: Option<i64>,

    /// Overwrite existing LICENSE file(s)
    #[arg(short, long)]
    pub force: bool,

    /// Update `license = "..."` in Cargo.toml
    #[arg(short, long)]
    pub cargo: bool,
}

#[derive(Debug, Deserialize)]
struct SpdxList {
    licenses: Vec<SpdxSummary>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpdxSummary {
    license_id: String,
    name: String,
    #[serde(default)]
    is_osi_approved: bool,
    #[serde(default)]
    is_deprecated_license_id: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpdxDetail {
    license_id: String,
    name: String,
    license_text: String,
}

pub fn run(args: LicenseArgs) -> Result<()> {
    match args.action {
        LicenseAction::Common(a) => cmd_common(a),
        LicenseAction::Info(a) => cmd_info(a),
        LicenseAction::List(a) => cmd_list(a),
        LicenseAction::Show(a) => cmd_show(a),
        LicenseAction::Use(a) => cmd_use(a),
    }
}

#[derive(Debug, Deserialize)]
struct GithubLicenseDetail {
    key: String,
    name: String,
    spdx_id: Option<String>,
    description: Option<String>,
    implementation: Option<String>,
    #[serde(default)]
    permissions: Vec<String>,
    #[serde(default)]
    conditions: Vec<String>,
    #[serde(default)]
    limitations: Vec<String>,
    html_url: Option<String>,
}

fn cmd_common(args: CommonArgs) -> Result<()> {
    let html = fetch_json(
        "https://choosealicense.com/licenses/",
        "Fetching common licenses from choosealicense.com...",
    )?;
    let doc = Html::parse_document(&html);

    let card_sel = Selector::parse("div.license-overview").unwrap();
    let name_sel = Selector::parse(".license-overview-name").unwrap();
    let link_sel = Selector::parse(".license-overview-name a[href], a[href*='/licenses/']").unwrap();
    let desc_sel = Selector::parse(".license-overview-description").unwrap();
    let th_sel = Selector::parse("table thead th, table tr th").unwrap();
    let td_sel = Selector::parse("table tbody td, table tr td").unwrap();
    let li_sel = Selector::parse("li").unwrap();

    let query = args.query.as_deref().map(str::to_lowercase);
    let width = wrap_width();
    let use_color = io::stdout().is_terminal();
    let mut count = 0usize;

    for card in doc.select(&card_sel) {
        let id = card
            .select(&link_sel)
            .next()
            .and_then(|a| a.value().attr("href"))
            .and_then(|href| href.trim_matches('/').rsplit('/').next())
            .or_else(|| card.value().attr("id"))
            .unwrap_or("")
            .trim();

        let name = card
            .select(&name_sel)
            .next()
            .map(|el| normalize_ws(&el.text().collect::<String>()))
            .unwrap_or_default();
        let desc = card
            .select(&desc_sel)
            .next()
            .map(|el| normalize_ws(&el.text().collect::<String>()))
            .unwrap_or_default();

        if name.is_empty() {
            continue;
        }

        if let Some(q) = &query {
            let hay = format!("{id} {name} {desc}").to_lowercase();
            if !hay.contains(q) {
                continue;
            }
        }

        let headers: Vec<String> = card
            .select(&th_sel)
            .map(|el| normalize_ws(&el.text().collect::<String>()).to_lowercase())
            .collect();
        let cells: Vec<Vec<String>> = card
            .select(&td_sel)
            .map(|td| {
                td.select(&li_sel)
                    .map(|li| clean_rule_text(&li.text().collect::<String>()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .collect();

        let mut perms = Vec::new();
        let mut conds = Vec::new();
        let mut limits = Vec::new();
        for (idx, header) in headers.iter().enumerate() {
            let Some(items) = cells.get(idx) else {
                continue;
            };
            if header.contains("permission") {
                perms.extend(items.iter().cloned());
            } else if header.contains("condition") {
                conds.extend(items.iter().cloned());
            } else if header.contains("limitation") {
                limits.extend(items.iter().cloned());
            }
        }

        if count > 0 {
            let rule = "─".repeat(width.min(60));
            if use_color {
                println!("\n\x1b[2;90m{rule}\x1b[0m\n");
            } else {
                println!("\n{rule}\n");
            }
        }
        count += 1;

        match (id.is_empty(), use_color) {
            (true, true) => println!("\x1b[1;35m▌ {name}\x1b[0m"),
            (true, false) => println!("▌ {name}"),
            (false, true) => println!("\x1b[1;35m▌ {name}\x1b[0m \x1b[90m({id})\x1b[0m"),
            (false, false) => println!("▌ {name} ({id})"),
        }

        if !desc.is_empty() {
            print_indented_wrapped(&desc, "  ", width);
        }

        if !perms.is_empty() || !conds.is_empty() || !limits.is_empty() {
            println!();
        }
        print_rule_row("✓", "\x1b[32m", "Permissions", &perms, width, use_color);
        print_rule_row("•", "\x1b[36m", "Conditions", &conds, width, use_color);
        print_rule_row("✗", "\x1b[31m", "Limitations", &limits, width, use_color);
    }

    if count == 0 {
        println!("No matching common licenses found.");
    } else if args.query.is_none() {
        let tip = "Tip: Run `ferris license info <id>` for details or `ferris license use <id>` to generate a LICENSE file.";
        if use_color {
            println!("\n\x1b[90m{tip}\x1b[0m");
        } else {
            println!("\n{tip}");
        }
    }

    Ok(())
}

fn clean_rule_text(raw: &str) -> String {
    normalize_ws(raw)
        .trim_start_matches(['✓', '✔', 'ⓘ', 'ℹ', '✕', '✗', '✖', '•'])
        .trim()
        .to_string()
}

fn print_indented_wrapped(text: &str, indent: &str, width: usize) {
    let inner_width = width.saturating_sub(indent.len()).max(30);
    for line in wrap_text(text, inner_width).lines() {
        println!("{indent}{line}");
    }
}

fn print_rule_row(
    symbol: &str,
    color: &str,
    label: &str,
    items: &[String],
    width: usize,
    use_color: bool,
) {
    if items.is_empty() {
        return;
    }

    let prefix = if use_color {
        format!("  {color}{symbol} {label:<11}\x1b[0m   ")
    } else {
        format!("  {symbol} {label:<11}   ")
    };
    let cont_indent = " ".repeat(18);
    let inner_width = width.saturating_sub(18).max(30);
    let wrapped = wrap_text(&items.join(", "), inner_width);

    for (idx, line) in wrapped.lines().enumerate() {
        if idx == 0 {
            println!("{prefix}{line}");
        } else {
            println!("{cont_indent}{line}");
        }
    }
}

fn cmd_info(args: InfoArgs) -> Result<()> {
    let key = github_license_key(&args.license);
    let url = format!("https://api.github.com/licenses/{key}");
    let user_agent = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

    let spinner = Spinner::start(format!("Fetching summary for {key}..."));
    let body = match ureq::get(&url)
        .header("User-Agent", user_agent)
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(mut resp) => resp
            .body_mut()
            .read_to_string()
            .context("Failed to read response from GitHub Licenses API")?,
        Err(ureq::Error::StatusCode(404)) => {
            bail!(
                "No summary found for '{}' (try `ferris license common` or `ferris license show {}`)",
                args.license,
                args.license
            );
        }
        Err(err) => return Err(err).context("Failed to query GitHub Licenses API"),
    };
    drop(spinner);

    let detail: GithubLicenseDetail =
        serde_json::from_str(&body).context("Failed to parse GitHub license JSON")?;
    let width = wrap_width();

    let spdx = detail.spdx_id.as_deref().unwrap_or(&detail.key);
    println!("\x1b[1;35m{}\x1b[0m \x1b[90m({spdx})\x1b[0m", detail.name);

    if let Some(desc) = &detail.description {
        println!("\n{}", wrap_text(desc.trim(), width));
    }

    if !detail.permissions.is_empty() {
        println!("\n\x1b[1;32mPermissions\x1b[0m");
        for p in &detail.permissions {
            println!("  \x1b[32m✓\x1b[0m {}", format_rule_slug(p));
        }
    }

    if !detail.conditions.is_empty() {
        println!("\n\x1b[1;36mConditions\x1b[0m");
        for c in &detail.conditions {
            println!("  \x1b[36m•\x1b[0m {}", format_rule_slug(c));
        }
    }

    if !detail.limitations.is_empty() {
        println!("\n\x1b[1;31mLimitations\x1b[0m");
        for l in &detail.limitations {
            println!("  \x1b[31m✗\x1b[0m {}", format_rule_slug(l));
        }
    }

    if let Some(how) = &detail.implementation {
        if !how.trim().is_empty() {
            println!("\n\x1b[1mHow to apply\x1b[0m");
            println!("{}", wrap_text(how.trim(), width));
        }
    }

    if let Some(html_url) = &detail.html_url {
        println!("\n\x1b[3;4;34m{html_url}\x1b[0m");
    }

    Ok(())
}

fn github_license_key(input: &str) -> String {
    let q = input.trim().to_lowercase();
    match q.as_str() {
        "apache" | "apache2" | "apache-2" => "apache-2.0".to_string(),
        "gpl3" | "gpl-3" | "gpl-3.0-only" => "gpl-3.0".to_string(),
        "gpl2" | "gpl-2" | "gpl-2.0-only" => "gpl-2.0".to_string(),
        "lgpl3" | "lgpl-3" | "lgpl-3.0-only" => "lgpl-3.0".to_string(),
        "agpl3" | "agpl-3" | "agpl-3.0-only" => "agpl-3.0".to_string(),
        "bsd2" | "bsd-2" => "bsd-2-clause".to_string(),
        "bsd3" | "bsd-3" => "bsd-3-clause".to_string(),
        "mpl" | "mpl2" | "mpl-2" => "mpl-2.0".to_string(),
        "cc0" => "cc0-1.0".to_string(),
        "bsl" | "boost" => "bsl-1.0".to_string(),
        other => other.trim_end_matches("-only").to_string(),
    }
}

fn format_rule_slug(slug: &str) -> String {
    match slug {
        "commercial-use" => "Commercial use".to_string(),
        "modifications" => "Modification".to_string(),
        "distribution" => "Distribution".to_string(),
        "private-use" => "Private use".to_string(),
        "patent-use" => "Patent use".to_string(),
        "include-copyright" => "License and copyright notice".to_string(),
        "include-copyright--source" => "License and copyright notice (source)".to_string(),
        "document-changes" => "State changes".to_string(),
        "disclose-source" => "Disclose source".to_string(),
        "network-use-disclose" => "Network use is distribution".to_string(),
        "same-license" => "Same license".to_string(),
        "same-license--file" => "Same license (file)".to_string(),
        "same-license--library" => "Same license (library)".to_string(),
        "liability" | "no-liability" => "Liability".to_string(),
        "warranty" => "Warranty".to_string(),
        "trademark-use" => "Trademark use".to_string(),
        other => {
            let clean = other.replace("--", " / ").replace('-', " ");
            let mut chars = clean.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cmd_list(args: ListArgs) -> Result<()> {
    let list = fetch_spdx_list()?;
    let query = args.query.as_deref().map(str::to_lowercase);

    let mut matches: Vec<&SpdxSummary> = list
        .licenses
        .iter()
        .filter(|l| args.all || !l.is_deprecated_license_id)
        .filter(|l| !args.osi || l.is_osi_approved)
        .filter(|l| {
            let Some(q) = &query else {
                return true;
            };
            l.license_id.to_lowercase().contains(q) || l.name.to_lowercase().contains(q)
        })
        .collect();

    matches.sort_by(|a, b| a.license_id.cmp(&b.license_id));

    if matches.is_empty() {
        println!("No matching licenses found.");
        return Ok(());
    }

    for item in &matches {
        let mut tags = Vec::new();
        if item.is_osi_approved {
            tags.push("OSI");
        }
        if item.is_deprecated_license_id {
            tags.push("deprecated");
        }

        if tags.is_empty() {
            println!("{:<24} | {}", item.license_id, item.name);
        } else {
            println!("{:<24} | {} [{}]", item.license_id, item.name, tags.join(", "));
        }
    }

    Ok(())
}

fn cmd_show(args: ShowArgs) -> Result<()> {
    let list = fetch_spdx_list()?;
    let summary = resolve_license(&list.licenses, &args.license)?;
    let detail = fetch_spdx_detail(&summary.license_id)?;

    let body = if args.raw {
        detail.license_text
    } else {
        let year = args.year.unwrap_or_else(current_year);
        let author = resolve_author(args.author);
        let project = detect_project_name();
        fill_placeholders(&detail.license_text, year, &author, project.as_deref())
    };

    println!("\x1b[1;35m{} ({})\x1b[0m\n", detail.license_id, detail.name);
    println!("{body}");
    Ok(())
}

fn cmd_use(args: UseArgs) -> Result<()> {
    if args.licenses.len() > 1 && args.out.is_some() {
        bail!("--out can only be used when generating a single license");
    }

    let list = fetch_spdx_list()?;
    let year = args.year.unwrap_or_else(current_year);
    let author = resolve_author(args.author);
    let project = detect_project_name();

    let mut resolved_ids = Vec::with_capacity(args.licenses.len());
    for raw in &args.licenses {
        resolved_ids.push(resolve_license(&list.licenses, raw)?.license_id.clone());
    }

    let mut writes: Vec<(PathBuf, String)> = Vec::new();
    for id in &resolved_ids {
        let detail = fetch_spdx_detail(id)?;
        let text = fill_placeholders(&detail.license_text, year, &author, project.as_deref());

        let path = if let Some(custom) = &args.out {
            custom.clone()
        } else if resolved_ids.len() == 1 {
            PathBuf::from("LICENSE")
        } else {
            PathBuf::from(license_filename(id))
        };

        if path.exists() && !args.force {
            bail!(
                "{} already exists (pass --force to overwrite)",
                path.display()
            );
        }

        writes.push((path, text));
    }

    for (path, text) in &writes {
        fs::write(path, text).with_context(|| format!("Failed to write {}", path.display()))?;
        println!("\x1b[32m✓\x1b[0m Wrote {}", path.display());
    }

    if args.cargo {
        let expr = resolved_ids.join(" OR ");
        update_cargo_toml(&expr)?;
        println!("\x1b[32m✓\x1b[0m Updated Cargo.toml -> license = \"{expr}\"");
    }

    Ok(())
}

fn fetch_spdx_list() -> Result<SpdxList> {
    let body = fetch_json(SPDX_LIST_URL, "Fetching SPDX license list...")?;
    serde_json::from_str(&body).context("Failed to parse SPDX licenses.json")
}

fn fetch_spdx_detail(id: &str) -> Result<SpdxDetail> {
    let url = format!("https://spdx.org/licenses/{id}.json");
    let body = fetch_json(&url, &format!("Fetching {id} license..."))?;
    serde_json::from_str(&body).with_context(|| format!("Failed to parse SPDX detail for {id}"))
}

fn fetch_json(url: &str, msg: &str) -> Result<String> {
    let user_agent = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
    let spinner = Spinner::start(msg);

    let body = match ureq::get(url).header("User-Agent", user_agent).call() {
        Ok(mut resp) => resp
            .body_mut()
            .read_to_string()
            .context("Failed to read response body")?,
        Err(ureq::Error::StatusCode(404)) => {
            bail!("License not found at {url}");
        }
        Err(err) => return Err(err).with_context(|| format!("Failed to fetch {url}")),
    };

    drop(spinner);
    Ok(body)
}

fn resolve_license<'a>(licenses: &'a [SpdxSummary], input: &str) -> Result<&'a SpdxSummary> {
    let q = input.trim().to_lowercase();

    let canonical = match q.as_str() {
        "apache" | "apache2" | "apache-2" => "apache-2.0",
        "gpl3" | "gpl-3" | "gpl-3.0" => "gpl-3.0-only",
        "gpl2" | "gpl-2" | "gpl-2.0" => "gpl-2.0-only",
        "lgpl3" | "lgpl-3" | "lgpl-3.0" => "lgpl-3.0-only",
        "agpl3" | "agpl-3" | "agpl-3.0" => "agpl-3.0-only",
        "bsd2" | "bsd-2" => "bsd-2-clause",
        "bsd3" | "bsd-3" => "bsd-3-clause",
        "mpl" | "mpl2" | "mpl-2" => "mpl-2.0",
        "cc0" => "cc0-1.0",
        other => other,
    };

    if let Some(exact) = licenses
        .iter()
        .filter(|l| l.license_id.eq_ignore_ascii_case(canonical))
        .min_by_key(|l| l.is_deprecated_license_id)
    {
        return Ok(exact);
    }

    let candidates: Vec<&SpdxSummary> = licenses
        .iter()
        .filter(|l| !l.is_deprecated_license_id)
        .filter(|l| {
            l.license_id.to_lowercase().contains(&q) || l.name.to_lowercase().contains(&q)
        })
        .collect();

    match candidates.as_slice() {
        [] => bail!("No SPDX license found matching '{input}'. Try `ferris license list`."),
        [only] => Ok(only),
        many => {
            let preview: Vec<&str> = many.iter().take(8).map(|l| l.license_id.as_str()).collect();
            bail!(
                "Ambiguous license '{input}'. Matches include: {}",
                preview.join(", ")
            );
        }
    }
}

fn license_filename(spdx_id: &str) -> String {
    let short = spdx_id
        .split('-')
        .next()
        .unwrap_or(spdx_id)
        .to_uppercase();
    format!("LICENSE-{short}")
}

fn fill_placeholders(text: &str, year: i64, author: &str, project: Option<&str>) -> String {
    let year_str = year.to_string();
    let mut out = text.to_string();

    for pat in ["<year>", "[yyyy]", "[year]", "<yyyy>"] {
        out = replace_ci(&out, pat, &year_str);
    }

    for pat in [
        "<copyright holders>",
        "<copyright holder>",
        "[name of copyright owner]",
        "[fullname]",
        "<owner>",
        "<name of author>",
        "<author>",
    ] {
        out = replace_ci(&out, pat, author);
    }

    if let Some(proj) = project {
        for pat in ["<program>", "[program]"] {
            out = replace_ci(&out, pat, proj);
        }
    }

    out
}

fn replace_ci(haystack: &str, needle: &str, replacement: &str) -> String {
    let re = RegexBuilder::new(&regex::escape(needle))
        .case_insensitive(true)
        .build()
        .expect("escaped regex is valid");
    re.replace_all(haystack, NoExpand(replacement)).into_owned()
}

fn resolve_author(explicit: Option<String>) -> String {
    if let Some(name) = explicit {
        return name;
    }

    if let Ok(output) = Command::new("git").args(["config", "user.name"]).output() {
        if output.status.success() {
            let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !name.is_empty() {
                return name;
            }
        }
    }

    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "<copyright holders>".to_string())
}

fn detect_project_name() -> Option<String> {
    if let Ok(cargo) = fs::read_to_string("Cargo.toml") {
        let mut in_pkg = false;
        for line in cargo.lines() {
            let trimmed = line.trim();
            if trimmed == "[package]" {
                in_pkg = true;
                continue;
            }
            if trimmed.starts_with('[') {
                in_pkg = false;
            }
            if in_pkg {
                if let Some((k, v)) = trimmed.split_once('=') {
                    if k.trim() == "name" {
                        return Some(v.trim().trim_matches('"').to_string());
                    }
                }
            }
        }
    }

    std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
}

fn update_cargo_toml(license_expr: &str) -> Result<()> {
    let path = Path::new("Cargo.toml");
    if !path.exists() {
        bail!("No Cargo.toml found in the current directory");
    }

    let content = fs::read_to_string(path).context("Failed to read Cargo.toml")?;
    let mut lines: Vec<String> = content.lines().map(ToString::to_string).collect();

    let Some(pkg_start) = lines.iter().position(|l| l.trim() == "[package]") else {
        bail!("Could not find [package] section in Cargo.toml");
    };

    let pkg_end = lines[pkg_start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map(|i| pkg_start + 1 + i)
        .unwrap_or(lines.len());

    let new_line = format!("license = \"{license_expr}\"");

    if let Some(pos) = lines[pkg_start + 1..pkg_end]
        .iter()
        .position(|l| l.split_once('=').is_some_and(|(k, _)| k.trim() == "license"))
    {
        lines[pkg_start + 1 + pos] = new_line;
    } else {
        let insert_at = lines[pkg_start + 1..pkg_end]
            .iter()
            .position(|l| {
                l.split_once('=')
                    .is_some_and(|(k, _)| matches!(k.trim(), "edition" | "version"))
            })
            .map(|i| pkg_start + 2 + i)
            .unwrap_or(pkg_start + 1);
        lines.insert(insert_at, new_line);
    }

    let mut updated = lines.join("\n");
    if content.ends_with('\n') {
        updated.push('\n');
    }

    fs::write(path, updated).context("Failed to write Cargo.toml")?;
    Ok(())
}

fn current_year() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = mp + if mp < 10 { 3 } else { -9 };
    y + if m <= 2 { 1 } else { 0 }
}
