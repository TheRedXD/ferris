use anyhow::{Result, bail};
use clap::Args;
use scraper::{ElementRef, Html, Selector};

use crate::rustdoc::{
    STD_BASE_URL, fetch_page, fetch_std_index, format_docblocks, search_items,
};

#[derive(Args)]
pub struct WhatisArgs {
    /// Query to search (supports `10/query` to limit and `@query` to read docs)
    #[arg(required = true)]
    pub query: Vec<String>,

    /// Maximum number of search results to print
    #[arg(short = 'n', long)]
    pub limit: Option<usize>,

    /// Open the top match and print its documentation
    #[arg(short, long)]
    pub explain: bool,
}

pub fn run(args: WhatisArgs) -> Result<()> {
    let raw = args.query.join(" ");
    let mut query = raw.trim();
    let mut limit = args.limit;
    let mut explain = args.explain;

    if let Some((prefix, rest)) = query.split_once('/') {
        if let Ok(n) = prefix.trim().parse::<usize>() {
            limit = limit.or(Some(n));
            query = rest.trim();
        }
    }

    if let Some(rest) = query.strip_prefix('@') {
        explain = true;
        query = rest.trim();
    }

    if query.is_empty() {
        bail!("Hmm, you're supposed to enter something to search!");
    }

    let items = fetch_std_index()?;
    let matches = search_items(&items, query, None);

    // Fallback: if `Type::method` was searched, inspect the parent type's page
    if matches.is_empty() {
        if let Some((parent_q, member)) = query.rsplit_once("::") {
            if let Some(parent) = search_items(&items, parent_q, None).first() {
                return handle_member_lookup(parent.href.as_str(), &parent.path, member, explain);
            }
        }
        bail!("Seems like we couldn't find '{query}'. Did you misspell it?");
    }

    if explain {
        let top = matches[0];
        let url = format!("{STD_BASE_URL}{}", top.href);
        let html = fetch_page(&url, &format!("Fetching {}...", top.path))?;
        let doc = Html::parse_document(&html);

        let top_doc_sel =
            Selector::parse("details.top-doc > div.docblock, #main-content > div.docblock").unwrap();
        let fallback_sel = Selector::parse("div.docblock").unwrap();

        let selected: Vec<_> = doc.select(&top_doc_sel).collect();
        let docs = if !selected.is_empty() {
            format_docblocks(selected)
        } else {
            format_docblocks(doc.select(&fallback_sel).take(1))
        };

        print_explained(&format!("{} | {}", top.kind, top.path), &docs, &url);
        return Ok(());
    }

    let iter = matches.into_iter().take(limit.unwrap_or(usize::MAX));
    for item in iter {
        println!("{} | {}", item.kind, item.path);
    }

    Ok(())
}

fn handle_member_lookup(
    parent_href: &str,
    parent_path: &str,
    member: &str,
    explain: bool,
) -> Result<()> {
    let base_url = format!("{STD_BASE_URL}{parent_href}");
    let html = fetch_page(&base_url, &format!("Checking {parent_path}::{member}..."))?;
    let doc = Html::parse_document(&html);

    let candidates = [
        ("method", format!("method.{member}")),
        ("method", format!("tymethod.{member}")),
        ("type", format!("associatedtype.{member}")),
        ("constant", format!("associatedconstant.{member}")),
    ];

    for (kind, id) in candidates {
        let sec_sel = Selector::parse(&format!("[id='{id}']")).unwrap();
        let Some(section) = doc.select(&sec_sel).next() else {
            continue;
        };

        let full_url = format!("{base_url}#{id}");
        let header = format!("{kind} | {parent_path}::{member}");

        if !explain {
            println!("{header}");
            return Ok(());
        }

        let docblock_sel = Selector::parse("div.docblock").unwrap();
        let mut docs = String::new();

        if let Some(parent) = section.parent().and_then(ElementRef::wrap) {
            if let Some(grandparent) = parent.parent().and_then(ElementRef::wrap) {
                docs = format_docblocks(grandparent.select(&docblock_sel).take(1));
            }
        }

        print_explained(&header, &docs, &full_url);
        return Ok(());
    }

    bail!("Couldn't find '{member}' on '{parent_path}'");
}

fn print_explained(title: &str, docs: &str, url: &str) {
    println!("\x1b[1;35m{title}\x1b[0m");
    if !docs.is_empty() {
        println!("\n{docs}\n");
    }
    println!("\x1b[3;4;34m{url}\x1b[0m");
}
