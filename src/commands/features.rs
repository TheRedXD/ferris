use std::collections::{BTreeMap, HashSet, VecDeque};

use anyhow::{Context, Result, bail};
use clap::Args;
use semver::Version;
use serde::Deserialize;

use crate::spinner::Spinner;

#[derive(Args)]
pub struct FeaturesArgs {
    /// Name of the crate on crates.io
    pub package: String,

    /// Specific version to inspect (defaults to latest non-yanked)
    #[arg(short, long, default_value = "latest")]
    pub version: String,

    /// Show what each feature enables
    #[arg(short, long)]
    pub details: bool,
}

#[derive(Debug, Deserialize)]
struct IndexPackage {
    vers: String,
    #[serde(default)]
    deps: Vec<IndexDep>,
    #[serde(default)]
    features: BTreeMap<String, Vec<String>>,
    features2: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default)]
    yanked: bool,
}

#[derive(Debug, Deserialize)]
struct IndexDep {
    name: String,
    #[serde(default)]
    optional: bool,
}

pub fn run(args: FeaturesArgs) -> Result<()> {
    let crate_name = args.package.trim().to_lowercase();
    let url = sparse_index_url(&crate_name)?;

    let user_agent = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

    let spinner = Spinner::start(format!("Fetching {crate_name} from crates.io..."));
    let body = match ureq::get(&url).header("User-Agent", user_agent).call() {
        Ok(mut resp) => resp
            .body_mut()
            .read_to_string()
            .context("Failed to read response from crates.io index")?,
        Err(ureq::Error::StatusCode(404)) => {
            bail!("Crate '{crate_name}' was not found on crates.io");
        }
        Err(err) => return Err(err).context("Failed to query crates.io sparse index"),
    };
    drop(spinner);

    let versions: Vec<IndexPackage> = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()
        .context("Failed to parse crates.io index JSON")?;

    let selected = select_version(&versions, &args.version, &crate_name)?;
    let features = collect_features(selected);
    let defaults = default_enabled_features(&features);

    let yanked_tag = if selected.yanked { " (yanked)" } else { "" };
    println!(
        "Package {} v{}{} has {} features:",
        crate_name,
        selected.vers,
        yanked_tag,
        features.len()
    );

    let ordered = features
        .iter()
        .filter(|(name, _)| *name == "default")
        .chain(
            features
                .iter()
                .filter(|(name, _)| *name != "default" && defaults.contains(name.as_str())),
        )
        .chain(
            features
                .iter()
                .filter(|(name, _)| *name != "default" && !defaults.contains(name.as_str())),
        );

    for (name, enables) in ordered {
        let default_tag = if defaults.contains(name.as_str()) {
            " (default)"
        } else {
            ""
        };

        if args.details {
            println!("- {name}{default_tag}: [{}]", enables.join(", "));
        } else {
            println!("- {name}{default_tag}");
        }
    }

    Ok(())
}

fn sparse_index_url(name: &str) -> Result<String> {
    if name.is_empty() || !name.is_ascii() {
        bail!("Invalid crate name '{name}'");
    }

    let path = match name.len() {
        1 => format!("1/{name}"),
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    };

    Ok(format!("https://index.crates.io/{path}"))
}

fn select_version<'a>(
    versions: &'a [IndexPackage],
    requested: &str,
    crate_name: &str,
) -> Result<&'a IndexPackage> {
    if requested != "latest" {
        return versions
            .iter()
            .find(|p| p.vers == requested)
            .with_context(|| format!("Version '{requested}' not found for '{crate_name}'"));
    }

    let mut parsed: Vec<(Version, &IndexPackage)> = versions
        .iter()
        .filter(|p| !p.yanked)
        .filter_map(|p| Version::parse(&p.vers).ok().map(|v| (v, p)))
        .collect();

    parsed.sort_by(|a, b| a.0.cmp(&b.0));

    parsed
        .iter()
        .rev()
        .find(|(v, _)| v.pre.is_empty())
        .or_else(|| parsed.last())
        .map(|(_, pkg)| *pkg)
        .with_context(|| format!("No non-yanked versions found for '{crate_name}'"))
}

fn collect_features(pkg: &IndexPackage) -> BTreeMap<String, Vec<String>> {
    let mut merged = pkg.features.clone();
    if let Some(f2) = &pkg.features2 {
        merged.extend(f2.clone());
    }
    let merged_cl = merged.clone();
    let explicit_dep_refs: HashSet<&str> = merged_cl
        .values()
        .flatten()
        .filter_map(|item| item.strip_prefix("dep:"))
        .collect();
    for dep in &pkg.deps {
        if dep.optional
            && !explicit_dep_refs.contains(dep.name.as_str())
            && !merged.contains_key(&dep.name)
        {
            merged.insert(dep.name.clone(), vec![format!("dep:{}", dep.name)]);
        }
    }

    merged
}

fn default_enabled_features(features: &BTreeMap<String, Vec<String>>) -> HashSet<String> {
    let mut enabled = HashSet::new();
    let mut queue = VecDeque::new();

    if features.contains_key("default") {
        queue.push_back("default".to_string());
    }

    while let Some(feat) = queue.pop_front() {
        let Some(items) = features.get(&feat) else {
            continue;
        };

        for item in items {
            let target = if item.starts_with("dep:") {
                None
            } else if let Some((dep, _)) = item.split_once('/') {
                if dep.ends_with('?') { None } else { Some(dep) }
            } else {
                Some(item.as_str())
            };

            if let Some(name) = target {
                if name != "default"
                    && features.contains_key(name)
                    && enabled.insert(name.to_string())
                {
                    queue.push_back(name.to_string());
                }
            }
        }
    }

    enabled
}
