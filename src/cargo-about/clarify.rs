use anyhow::Context as _;
use cargo_about::licenses::fetch::GitCache;
use krates::Utf8PathBuf as PathBuf;

fn parse_subsection(s: &str) -> anyhow::Result<(Option<String>, Option<String>)> {
    let pos = s
        .find("!!")
        .with_context(|| format!("unable to find '!!' in {s}"))?;

    let start = &s[..pos];
    let end = &s[pos + 1..];

    Ok((
        (!start.is_empty()).then(|| start.to_owned()),
        (!end.is_empty()).then(|| end.to_owned()),
    ))
}

#[derive(clap::Subcommand, Debug)]
pub enum Subcommand {
    /// Reads the license information from a path on disk
    Path {
        /// The path root
        root: PathBuf,
    },
    /// Pulls the file from a git repository
    Repo {
        /// The git revision to retrieve. Can either be a commit hash or a tag.
        rev: String,
        /// The full URL to the git repo. Only `github.com`, `gitlab.com`, and `bitbucket.org` are currently supported.
        repo: url::Url,
    },
    /// Retrieves the file from the git repository and commit associated with
    /// the specified crate and version
    Crate {
        /// The crate's `<name>-<version>` spec to retrieve. The crate source must already be downloaded.
        spec: String,
    },
}

#[derive(clap::Parser, Debug)]
pub struct Args {
    /// One or more subsections in the file which is itself its own license.
    /// Uses `!!` as the separator between the start and end of the subsection
    #[clap(long, short, value_parser = parse_subsection)]
    subsections: Vec<(Option<String>, Option<String>)>,
    /// The minimum confidence score a license must have
    #[clap(long, default_value = "0.8")]
    threshold: f32,
    /// The relative file path from the root of the source
    path: PathBuf,
    #[clap(subcommand)]
    cmd: Subcommand,
}

fn push_unique_license<'a>(
    seen: &mut Vec<&'a str>,
    final_expression: &mut String,
    name: &'a str,
) -> bool {
    if seen.contains(&name) {
        return false;
    }

    if !seen.is_empty() {
        final_expression.push_str(" AND ");
    }

    seen.push(name);
    final_expression.push_str(name);
    true
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod dedup_tests {
    use super::push_unique_license;

    #[test]
    fn deduplicates_exact_license_ids_not_substrings() {
        let mut seen = Vec::new();
        let mut expr = String::new();

        assert!(push_unique_license(&mut seen, &mut expr, "MIT-0"));
        assert!(push_unique_license(
            &mut seen,
            &mut expr,
            "BSD-3-Clause-Clear"
        ));
        assert!(push_unique_license(&mut seen, &mut expr, "MIT"));
        assert!(push_unique_license(&mut seen, &mut expr, "BSD-3-Clause"));
        assert!(!push_unique_license(&mut seen, &mut expr, "MIT"));
        assert!(!push_unique_license(&mut seen, &mut expr, "MIT-0"));

        assert_eq!(
            expr,
            "MIT-0 AND BSD-3-Clause-Clear AND MIT AND BSD-3-Clause"
        );
        assert!(spdx::Expression::parse(&expr).is_ok());
    }
}

pub fn cmd(args: Args) -> anyhow::Result<()> {
    let contents = match args.cmd {
        Subcommand::Path { root } => {
            let full_path = root.join(&args.path);
            std::fs::read_to_string(&full_path)
                .with_context(|| format!("unable to read file '{full_path}'"))?
        }
        Subcommand::Repo { rev, repo } => {
            let gc = GitCache::online();

            gc.retrieve_remote(repo.as_str(), &rev, &args.path)
                .context("failed to retrieve remote file")?
        }
        Subcommand::Crate { spec } => {
            // Just hardcoding to the typical because I can't be bothered
            let mut chome = if let Some(home) = std::env::var_os("CARGO_HOME")
                && !home.is_empty()
            {
                let home = std::path::PathBuf::from(home);
                if home.is_absolute() {
                    home
                } else {
                    std::env::current_dir()
                        .context("unable to determine current directory")?
                        .join(&home)
                }
            } else {
                std::env::home_dir()
                    .context("unable to determine home directory")?
                    .join(".cargo")
            };

            chome.push("registry/src/index.crates.io-6f17d22bba15001f");

            let root = PathBuf::from_path_buf(chome)
                .map_err(|_e| anyhow::anyhow!("CARGO_HOME directory is not utf-8"))?;

            let crate_path = root.join(&spec);

            anyhow::ensure!(crate_path.exists(), "unable to find crate source");

            let path = crate_path.join("Cargo.toml");

            let manifest = std::fs::read_to_string(&path).context("failed to read Cargo.toml")?;

            let root = toml_span::parse(&manifest)
                .with_context(|| format!("failed to deserialize {path}"))?;
            let repo = root
                .pointer("/package/repository")
                .context("{path} did not specify a package.repository value")?
                .as_str()
                .with_context(|| "{path} had an invalid package.repository")?;

            let gc = GitCache::online();
            let vcs_info = GitCache::parse_vcs_info(&crate_path.join(".cargo_vcs_info.json"))
                .context("failed to read sha1")?;

            gc.retrieve_remote(repo, &vcs_info.git.sha1, &args.path)
                .with_context(|| {
                    let mut ctx = String::new();
                    ctx.push_str("failed to retrieve remote file");
                    if vcs_info.git.dirty {
                        ctx.reserve(15 + spec.len() + 50);
                        ctx.push_str(", note: crate '");
                        ctx.push_str(&spec);
                        ctx.push_str("' had dirty repository state when it was published");
                    }
                    ctx
                })?
        }
    };

    let subsections = if args.subsections.is_empty() {
        vec![(0..contents.len(), (None, None))]
    } else {
        let mut subs = Vec::with_capacity(args.subsections.len());

        for (start, end) in args.subsections {
            let start_ind = match &start {
                Some(start) => contents
                    .find(start)
                    .with_context(|| format!("unable to find start text '{start}'"))?,
                None => 0,
            };

            let end_ind = match &end {
                Some(end) => {
                    contents[start_ind..]
                        .find(end)
                        .with_context(|| format!("unable to find end text '{end}'"))?
                        + start_ind
                        + end.len()
                }
                None => 0,
            };

            subs.push((start_ind..end_ind, (start, end)));
        }

        subs
    };

    if contents.contains('\r') {
        log::warn!(
            "{} contains CRLF line endings, the checksums will be calculated with normal LF line endings to match checksum verification",
            args.path
        );
    }

    let license_store = cargo_about::licenses::store_from_cache()?;

    let strategy = spdx::detection::scan::Scanner::new(&license_store)
        .confidence_threshold(((args.threshold * 100.0) as u32).clamp(10, 100) as f32 / 100.0)
        .optimize(false)
        .max_passes(1);

    let mut final_expression = String::new();
    let mut seen_licenses = Vec::new();
    let mut files = Vec::with_capacity(subsections.len());

    use cargo_about::licenses::config::ClarificationFile;

    let file_name = args.path.file_name().unwrap().to_owned();

    for (ind, (subrange, (start, end))) in subsections.into_iter().enumerate() {
        let subsection = &contents[subrange];

        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);

        ctx.update(subsection.as_bytes());

        let checksum = ctx.finish();

        let text = spdx::detection::TextData::new(subsection);
        let scan_result = strategy.scan(&text);

        let found_license = scan_result
            .license
            .with_context(|| format!("failed to discern license for subsection:\n{subsection}"))?;
        let license = spdx::license_id(found_license.name).with_context(|| {
            format!(
                "detected license '{}' which is not a valid SPDX identifier",
                found_license.name
            )
        })?;

        println!("--- {ind}\n{subsection}\n{ind} ---");
        println!(
            "license: {} , confidence: {}",
            license.name, scan_result.score
        );

        // Some license files (read: ring) can have duplicates of the same license
        // but with different copyright holders
        if !push_unique_license(&mut seen_licenses, &mut final_expression, license.name) {
            log::info!(
                "ignoring license '{}', already present in expression",
                license.name
            );
        }

        files.push(ClarificationFile {
            path: file_name.clone().into(),
            license: Some(spdx::Expression::parse(license.name).with_context(|| {
                format!("failed to parse license {} as an expression", license.name)
            })?),
            checksum: cargo_about::to_hex(checksum.as_ref()),
            start,
            end,
        });
    }

    let overall_expression = spdx::Expression::parse(&final_expression).map_err(|e| {
        anyhow::anyhow!(
            "failed to parse '{final_expression}' as the total expression for all of the licenses: {e}",
        )
    })?;

    println!("license = '{overall_expression}'");

    for (i, file) in files.into_iter().enumerate() {
        if i > 0 {
            println!();
        }

        println!("[[files]]");
        println!("path = '{}'", file.path);
        println!("checksum = '{}'", file.checksum);

        if let Some(lic) = file.license {
            println!("license = '{lic}'");
        }

        if let Some(start) = file.start {
            println!("start = {start}");
        }
        if let Some(end) = file.end {
            println!("end = {end}");
        }
    }

    Ok(())
}
