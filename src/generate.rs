use std::collections::BTreeMap;

use crate::licenses::{self, LicenseInfo, LicenseSource};
use krates::Utf8PathBuf as PathBuf;
use krates::cm::Package;
use serde::{Serialize, Serializer};

#[derive(Clone, Serialize)]
pub struct UsedBy<'a> {
    #[serde(rename = "crate")]
    pub krate: &'a krates::cm::Package,
    pub path: Option<PathBuf>,
}

#[derive(Clone, Serialize)]
pub struct License<'a> {
    /// The full name of the license
    pub name: String,
    /// The SPDX short identifier for the license
    pub id: String,
    /// True if this is the first license of its kind in the flat array
    pub first_of_kind: bool,
    /// The full license text
    pub text: String,
    /// The path where the license text was sourced from
    pub source_path: Option<PathBuf>,
    /// The list of crates this license was applied to
    pub used_by: Vec<UsedBy<'a>>,
}

#[derive(Serialize)]
pub struct LicenseSet {
    /// Number of packages that use this license.
    pub count: usize,
    /// This license's human-readable name (e.g. "Apache License 2.0").
    pub name: String,
    /// This license's SPDX identifier (e.g. "Apache-2.0").
    pub id: String,
    /// Indices (in [`Input::crates`]) of the crates that use this license.
    pub indices: Vec<usize>,
    /// This license's text. Currently taken from the first crate that uses the license.
    pub text: String,
}

fn serialize_as_string<T: std::fmt::Display, S: Serializer>(
    value: &T,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

#[derive(Serialize)]
pub struct PackageLicense<'a> {
    /// The package itself.
    pub package: &'a Package,
    /// The package's license: either a SPDX license identifier, "Unknown", or "Ignore".
    #[serde(serialize_with = "serialize_as_string")]
    pub license: &'a LicenseInfo,
}

#[derive(Serialize)]
pub struct LicenseList<'a> {
    /// All license types (e.g. Apache, MIT) and the indices (in [`Input::crates`]) of the crates that use them.
    pub overview: Vec<LicenseSet>,
    /// All unique license *texts* (which may differ by e.g. copyright string, even among licenses of the same type),
    /// and the crates that use them.
    pub licenses: Vec<License<'a>>,
    /// All input packages/crates.
    pub crates: Vec<PackageLicense<'a>>,
}

/// Generate a list of all licenses from a list of crates gathered from [`licenses::Gatherer`] and a list of resolved
/// licenses and files from [`licenses::resolution::resolve`].
pub fn generate<'kl>(
    nfos: &'kl [licenses::KrateLicense<'kl>],
    resolved: &[Option<licenses::Resolved>],
    report_diagnostics: impl Fn(&[crate::licenses::resolution::Diagnostic]),
) -> anyhow::Result<LicenseList<'kl>> {
    use licenses::resolution::Severity;

    let mut num_errors = 0;

    let mut licenses = {
        let mut licenses = BTreeMap::new();
        for (krate_license, resolved) in nfos
            .iter()
            .zip(resolved.iter())
            .filter_map(|(kl, res)| res.as_ref().map(|res| (kl, res)))
        {
            if !resolved.diagnostics.is_empty() {
                report_diagnostics(&resolved.diagnostics);
            }

            num_errors += resolved
                .diagnostics
                .iter()
                .filter(|d| d.severity >= Severity::Error)
                .count();

            let license_iter = resolved.licenses.iter().flat_map(|license| {
                let mut license_texts = Vec::new();
                match &license.license {
                    spdx::LicenseItem::Spdx { id, .. } => {
                        let (lic_name, lic_id) = match &license.addition {
                            Some(addition) => (
                                format!("{} WITH {addition}", id.full_name),
                                format!("{} WITH {addition}", id.name),
                            ),
                            None => (id.full_name.to_owned(), id.name.to_owned()),
                        };

                        // Attempt to retrieve the actual license file from the crate, note that in some cases
                        // _sigh_ there are actually multiple license texts for the same license with different
                        // copyright holders/authors/attribution so we can't just return 1
                        license_texts.extend(krate_license
                            .license_files
                            .iter()
                            .filter_map(|lf| {
                                match &lf.kind {
                                    licenses::LicenseFileKind::Text(text)
                                    | licenses::LicenseFileKind::AddendumText(text, _) => {
                                        // Check if this is the actual license file we want
                                        let has_addition = match &lf.license {
                                            LicenseSource::Detected(did) => {
                                                if did != id {
                                                    return None;
                                                }
                                                false
                                            }
                                            LicenseSource::Clarified(expr) => {
                                                let mut matched = false;
                                                let mut has_add = false;
                                                for req in expr.requirements() {
                                                    if req.req.license.id().is_some_and(|did| did == *id) {
                                                        matched = true;
                                                        if req.req.addition == license.addition {
                                                            has_add = true;
                                                        }
                                                    }
                                                }
                                                if !matched {
                                                    return None;
                                                }
                                                has_add
                                            }
                                        };

                                        let mut text = text.clone();
                                        if !has_addition
                                            && let Some(spdx::AdditionItem::Spdx(exc)) =
                                                &license.addition
                                        {
                                            text.push_str("\n\n");
                                            text.push_str(exc.text());
                                        }

                                        Some(License {
                                            name: lic_name.clone(),
                                            id: lic_id.clone(),
                                            text,
                                            source_path: Some(lf.path.clone()),
                                            used_by: Vec::new(),
                                            first_of_kind: false,
                                        })
                                    }
                                    licenses::LicenseFileKind::Header => None,
                                }
                            }));

                        if license_texts.is_empty() {
                            log::debug!(
                                "unable to find text for license '{license}' for crate '{}', falling back to canonical text",
                                krate_license.krate
                            );

                            let mut text = id.text().to_owned();
                            if let Some(spdx::AdditionItem::Spdx(exc)) = &license.addition {
                                text.push_str("\n\n");
                                text.push_str(exc.text());
                            }

                            // If the crate doesn't have the actual license file,
                            // fallback to the canonical license text and emit a warning
                            license_texts.push(License {
                                name: lic_name,
                                id: lic_id,
                                text,
                                source_path: None,
                                used_by: Vec::new(),
                                first_of_kind: false,
                            });
                        }
                    }
                    spdx::LicenseItem::Other(license_ref) => {
                        // LicenseRef-* identifiers are project-specific by
                        // definition (askalono's SPDX corpus can never
                        // contain them), but a clarification (or a future
                        // REUSE-aware filename heuristic) may have
                        // populated `license_files` with the actual text.
                        // Mirror the Spdx arm's filter so consumers get
                        // the bundled text instead of an empty section.
                        license_texts.extend(krate_license
                            .license_files
                            .iter()
                            .filter_map(|lf| {
                                let LicenseSource::Clarified(expr) = &lf.license else { return None; };
                                if expr.requirements().any(|req| {
                                    let spdx::LicenseItem::Other(other) = &req.req.license else {return false;};
                                    other == license_ref
                                }) {
                                    return None;
                                }

                                match &lf.kind {
                                    licenses::LicenseFileKind::Text(text)
                                    | licenses::LicenseFileKind::AddendumText(text, _) => {
                                        let id_str = license_ref.to_string();
                                        Some(License {
                                            name: id_str.clone(),
                                            id: id_str,
                                            text: text.clone(),
                                            source_path: Some(lf.path.clone()),
                                            used_by: Vec::new(),
                                            first_of_kind: false,
                                        })
                                    }
                                    licenses::LicenseFileKind::Header => None,
                                }
                            }));

                        if license_texts.is_empty() {
                            // No canonical-text fallback (unlike the Spdx
                            // arm) — there's no canonical text for a
                            // project-specific LicenseRef-*. Surface the
                            // warning so the consumer knows their bundle
                            // is incomplete and they need to clarify.
                            log::warn!(
                                "{license} has no license file for crate '{}'",
                                krate_license.krate
                            );
                        }
                    }
                }

                license_texts
            });

            for license in license_iter {
                let entry = licenses
                    .entry(license.name.clone())
                    .or_insert_with(BTreeMap::new);

                let lic = entry.entry(license.text.clone()).or_insert_with(|| license);
                lic.used_by.push(UsedBy {
                    krate: krate_license.krate,
                    path: None,
                });
            }
        }

        let mut licenses: Vec<_> = licenses
            .into_values()
            .flat_map(|v| v.into_values())
            .collect();

        // Sort the krates that use a license lexicographically
        for lic in &mut licenses {
            lic.used_by.sort_by(|a, b| a.krate.id.cmp(&b.krate.id));
        }

        licenses.sort_by(|a, b| a.id.cmp(&b.id));
        licenses
    };

    if num_errors > 0 {
        anyhow::bail!(
            "encountered {num_errors} errors resolving licenses, unable to generate output"
        );
    }

    let mut overview: BTreeMap<&str, LicenseSet> = BTreeMap::new();

    for (ndx, lic) in licenses.iter_mut().enumerate() {
        let ls = overview.entry(&lic.id).or_insert_with(|| {
            lic.first_of_kind = true;
            LicenseSet {
                count: 0,
                name: lic.name.clone(),
                id: lic.id.clone(),
                indices: Vec::with_capacity(10),
                text: lic.text.clone(),
            }
        });
        ls.indices.push(ndx);
        ls.count += lic.used_by.len();
    }

    let mut overview = overview.into_values().collect::<Vec<_>>();
    // Show the most used licenses first
    overview.sort_by_key(|ls| std::cmp::Reverse(ls.count));

    let crates = nfos
        .iter()
        .filter(|nfo| !matches!(nfo.lic_info, LicenseInfo::Ignore))
        .map(|nfo| PackageLicense {
            package: &nfo.krate.0,
            license: &nfo.lic_info,
        })
        .collect();

    Ok(LicenseList {
        overview,
        licenses,
        crates,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Krate;
    use krates::cm;

    fn dummy_krate(name: &str) -> Krate {
        Krate(cm::Package {
            name: name.to_owned(),
            version: semver::Version::new(0, 1, 0),
            authors: Vec::new(),
            id: cm::PackageId {
                repr: format!("{name} 0.1.0 (path+file:///{name})"),
            },
            source: None,
            description: None,
            dependencies: Vec::new(),
            license: None,
            license_file: None,
            targets: Vec::new(),
            features: BTreeMap::new(),
            manifest_path: "Cargo.toml".into(),
            categories: Vec::new(),
            keywords: Vec::new(),
            readme: None,
            repository: None,
            homepage: None,
            documentation: None,
            edition: cm::Edition::E2021,
            metadata: serde_json::Value::Null,
            links: None,
            publish: None,
            default_run: None,
            rust_version: None,
        })
    }

    fn resolve_single(expr: &str) -> licenses::Resolved {
        let parsed = spdx::Expression::parse(expr).unwrap();
        licenses::Resolved {
            licenses: parsed.requirements().map(|r| r.req.clone()).collect(),
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn canonical_fallback_includes_exception_name_id_and_text() {
        let krate = dummy_krate("with-exception");
        let nfos = vec![licenses::KrateLicense {
            krate: &krate,
            lic_info: LicenseInfo::Expr(
                spdx::Expression::parse("GPL-3.0-only WITH Classpath-exception-2.0").unwrap(),
            ),
            license_files: Vec::new(),
        }];
        let resolved = vec![Some(resolve_single(
            "GPL-3.0-only WITH Classpath-exception-2.0",
        ))];

        let list = generate(&nfos, &resolved, |_| {}).unwrap();

        assert_eq!(list.licenses.len(), 1);
        let lic = &list.licenses[0];
        assert_eq!(lic.id, "GPL-3.0-only WITH Classpath-exception-2.0");
        assert_eq!(
            lic.name,
            "GNU General Public License v3.0 only WITH Classpath-exception-2.0"
        );
        let exc = spdx::exception_id("Classpath-exception-2.0").unwrap();
        assert!(lic.text.contains(exc.text()));
        assert_eq!(list.overview.len(), 1);
        assert_eq!(
            list.overview[0].id,
            "GPL-3.0-only WITH Classpath-exception-2.0"
        );
        assert_eq!(
            list.overview[0].name,
            "GNU General Public License v3.0 only WITH Classpath-exception-2.0"
        );
    }

    #[test]
    fn detected_base_license_file_appends_exception_text() {
        let krate = dummy_krate("apache-llvm");
        let apache = spdx::license_id("Apache-2.0").unwrap();
        let llvm = spdx::exception_id("LLVM-exception").unwrap();
        let nfos = vec![licenses::KrateLicense {
            krate: &krate,
            lic_info: LicenseInfo::Expr(
                spdx::Expression::parse("Apache-2.0 WITH LLVM-exception").unwrap(),
            ),
            license_files: vec![licenses::LicenseFile {
                license: LicenseSource::Detected(apache),
                path: "LICENSE-APACHE".into(),
                confidence: 1.0,
                kind: licenses::LicenseFileKind::Text("Apache License Text".to_owned()),
            }],
        }];
        let resolved = vec![Some(resolve_single("Apache-2.0 WITH LLVM-exception"))];

        let list = generate(&nfos, &resolved, |_| {}).unwrap();

        assert_eq!(list.licenses.len(), 1);
        let lic = &list.licenses[0];
        assert_eq!(lic.id, "Apache-2.0 WITH LLVM-exception");
        assert_eq!(lic.name, "Apache License 2.0 WITH LLVM-exception");
        assert_eq!(lic.text, format!("Apache License Text\n\n{}", llvm.text()));
    }

    #[test]
    fn clarified_file_with_exception_does_not_duplicate_exception_text() {
        let krate = dummy_krate("clarified-llvm");
        let expr = spdx::Expression::parse("Apache-2.0 WITH LLVM-exception").unwrap();
        let llvm = spdx::exception_id("LLVM-exception").unwrap();
        let nfos = vec![licenses::KrateLicense {
            krate: &krate,
            lic_info: LicenseInfo::Expr(expr.clone()),
            license_files: vec![licenses::LicenseFile {
                license: LicenseSource::Clarified(expr),
                path: "LICENSE".into(),
                confidence: 1.0,
                kind: licenses::LicenseFileKind::Text("Combined License + Exception".to_owned()),
            }],
        }];
        let resolved = vec![Some(resolve_single("Apache-2.0 WITH LLVM-exception"))];

        let list = generate(&nfos, &resolved, |_| {}).unwrap();

        assert_eq!(list.licenses.len(), 1);
        let lic = &list.licenses[0];
        assert_eq!(lic.id, "Apache-2.0 WITH LLVM-exception");
        assert_eq!(lic.text, "Combined License + Exception");
        assert!(!lic.text.contains(llvm.text()));
    }
}
