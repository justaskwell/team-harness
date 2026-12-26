//! Resolve dependencies and task changes against the candidate Git tree.
//! Local file presence can explain omissions, never recipient availability.
use super::{
    Result, Team,
    git::{Entry, Tree},
    publish::Item,
    view::View,
};
use crate::{resources::readiness, schedule};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Included, Unbounded},
    path::Path,
};

const ROOT: &str = ".agents/skills/";

/// Only an explicit selection changes the team tree. A later edit on that
/// same path remains in the preview's ordinary remaining-files list.
struct Changes<'a> {
    selected: BTreeSet<&'a str>,
    retained: BTreeSet<&'a str>,
}

impl<'a> Changes<'a> {
    fn relevant(paths: &BTreeSet<&'a str>, prefix: &str, report: &Value) -> BTreeSet<&'a str> {
        let mut relevant = paths
            .range::<str, _>((Included(prefix), Unbounded))
            .take_while(|p| p.starts_with(prefix))
            .copied()
            .collect::<BTreeSet<_>>();
        for reference in report["references"].as_array().into_iter().flatten() {
            if let Some(target) = reference["path"].as_str()
                && let Some(path) = paths.get(target)
            {
                relevant.insert(*path);
            }
        }
        relevant
    }

    fn explain(
        &self,
        name: &str,
        mut report: Value,
        before: &Tree,
        after: &Tree,
        root: &Path,
        read: &impl Fn(&Entry) -> Option<Vec<u8>>,
    ) -> Option<Value> {
        let prefix = format!("{ROOT}{name}/");
        let selected = Self::relevant(&self.selected, &prefix, &report);
        if selected.is_empty() {
            return None;
        }
        let package_changed = selected.iter().any(|p| p.starts_with(&prefix));
        let header = format!("{prefix}SKILL.md");
        let change = if !package_changed {
            "dependency"
        } else if !before.contains_key(&header) {
            "added"
        } else if !after.contains_key(&header) {
            "deleted"
        } else {
            "modified"
        };
        let deleted: Vec<_> = selected
            .iter()
            .filter(|&&p| !after.contains_key(p))
            .collect();
        let executable: Vec<_> = selected
            .iter()
            .filter(|&&p| after.get(p).is_some_and(|e| e.mode == "100755"))
            .collect();
        let schedules = schedules(name, before, after, package_changed, read);
        if !report.is_null() && schedules.blocked() {
            report["status"] = json!("blocked");
        }
        let mut retained = Self::relevant(&self.retained, &prefix, &report);
        // New custom paths and ignored files can be absent from the default
        // selection. Check names only, never load the omitted content.
        let missing = report["references"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["status"] == "missing")
            .filter_map(|r| r["path"].as_str())
            .chain(schedules.missing_entries.iter().map(String::as_str));
        for path in missing {
            if !self.selected.contains(path)
                && !retained.contains(path)
                && readiness::disk(root, Path::new(path)) == readiness::State::Present
            {
                retained.insert(path);
            }
        }
        let unpublished: Vec<_> = retained
            .iter()
            .filter(|&&p| !after.contains_key(p))
            .collect();
        Some(json!({
            "name":name, "change":change, "selected":selected, "retained":retained, "unpublished":unpublished,
            "executable":executable, "deleted":deleted, "readiness":report, "schedules":schedules
        }))
    }
}

/// Use the existing metadata validation pass to find references from
/// unchanged Skills to selected workspace files, without another Git scan.
pub(super) fn validate(
    team: &Team<'_>,
    view: &View,
    candidate: &Tree,
    changes: &[Item],
    remaining: &[String],
    warnings: &mut BTreeSet<String>,
) -> Result<Vec<Value>> {
    let selected = changes
        .iter()
        .map(|item| item.path.as_str())
        .collect::<BTreeSet<_>>();
    // An unselected custom dependency may exist only in the index or a local commit.
    let local_only = view
        .index
        .keys()
        .chain(view.committed.keys())
        .filter(|p| !view.team.contains_key(*p) && th_resources::allowed(p));
    let retained = remaining
        .iter()
        .chain(local_only)
        .map(String::as_str)
        .filter(|p| !selected.contains(p))
        .collect();
    let selection = Changes { selected, retained };
    let mut rows = BTreeMap::new();
    let mut add = |name: &str, report: Value| {
        if let Some(row) =
            selection.explain(name, report, &view.team, candidate, team.root, &|entry| {
                team.contents(entry).ok()
            })
        {
            rows.insert(name.to_owned(), row);
        }
    };
    team.repository()
        .validate_and_visit(candidate, |name, markdown| {
            add(name, inspect_guide(name, markdown, candidate, warnings));
        })?;
    for item in changes {
        if item.selected.is_none()
            && let Some(th_resources::Metadata::Skill(name)) = th_resources::metadata(&item.path)
        {
            add(name, Value::Null);
        }
    }
    Ok(rows.into_values().collect())
}

fn inspect_guide(
    name: &str,
    markdown: &str,
    tree: &Tree,
    warnings: &mut BTreeSet<String>,
) -> Value {
    let report = readiness::inspect(name, markdown, |p| file_state(tree, p), false);
    // A truncated list could hide a dependency on the selected path even
    // when there is no known intersection with this Skill.
    if report["issues"]
        .as_array()
        .is_some_and(|issues| issues.iter().any(|issue| issue == "limit_reached"))
    {
        warnings.insert(format!(
            "Partial Skill inspection for {name}. Check the guide for additional dependencies."
        ));
    }
    report
}

fn file_state(tree: &Tree, path: &str) -> readiness::State {
    if tree.contains_key(path) {
        return readiness::State::Present;
    }
    let prefix = format!("{path}/");
    if tree
        .range(prefix.clone()..)
        .next()
        .is_some_and(|(p, _)| p.starts_with(&prefix))
    {
        readiness::State::Unverified
    } else {
        readiness::State::Missing
    }
}

#[derive(Default, serde::Serialize)]
struct Schedules {
    review: BTreeSet<String>,
    added: BTreeSet<String>,
    removed: BTreeSet<String>,
    invalid: bool,
    previous_invalid: bool,
    missing_entries: BTreeSet<String>,
    not_executable: BTreeSet<String>,
}

impl Schedules {
    fn blocked(&self) -> bool {
        self.invalid || !self.missing_entries.is_empty() || !self.not_executable.is_empty()
    }
}

fn schedules(
    skill: &str,
    before: &Tree,
    after: &Tree,
    package_changed: bool,
    read: &impl Fn(&Entry) -> Option<Vec<u8>>,
) -> Schedules {
    let path = format!("{ROOT}{skill}/schedules.yaml");
    let load = |entry: Option<&Entry>| {
        let Some(e) = entry else {
            return Some(Vec::new());
        };
        let bytes = read(e)?;
        schedule::parse_recipe(skill, std::str::from_utf8(&bytes).ok()?).ok()
    };
    let previous = before.get(&path);
    let candidate = after.get(&path);
    let next = load(candidate);
    let old = if previous == candidate {
        next.clone()
    } else {
        load(previous)
    };
    let mut result = Schedules {
        invalid: next.is_none(),
        previous_invalid: old.is_none(),
        ..Schedules::default()
    };
    // A malformed recipe has unknown membership. Do not report wholesale
    // removal or addition of schedules merely because one side cannot parse.
    if package_changed && let (Some(old), Some(next)) = (&old, &next) {
        let was: BTreeSet<_> = old.iter().map(|t| t.name.clone()).collect();
        let now: BTreeSet<_> = next.iter().map(|t| t.name.clone()).collect();
        result.review = was.intersection(&now).cloned().collect();
        result.added = &now - &was;
        result.removed = &was - &now;
    }
    for task in next.into_iter().flatten() {
        let index = match task.script_index() {
            Ok(None) => continue,
            Ok(Some(i)) => i,
            Err(_) => {
                result.invalid = true;
                continue;
            }
        };
        let path = Path::new(task.run[index].trim_start_matches("./"));
        let normalized: std::path::PathBuf = path.components().collect();
        let relative = normalized.to_str().unwrap_or_default();
        if !th_resources::safe(relative) {
            result.invalid = true;
            continue;
        }
        let entry = format!("{ROOT}{skill}/{relative}");
        match after.get(&entry) {
            None => {
                result.missing_entries.insert(entry);
            }
            Some(e) if index == 0 && e.mode != "100755" => {
                result.not_executable.insert(entry);
            }
            _ => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = ".agents/skills/demo/SKILL.md";
    const RECIPE: &str = ".agents/skills/demo/schedules.yaml";
    const SCRIPT: &str = ".agents/skills/demo/scripts/run.sh";
    const DATA: &str = r#"version: 1
schedules:
  - name: direct
    description: Run helper
    cron: "0 3 * * *"
    run: ["./scripts/run.sh"]
  - name: interpreted
    description: Run check
    cron: "15 3 * * *"
    run: [python3, scripts/test.py, "other.txt"]
"#;

    fn file(oid: &str) -> Entry {
        Entry {
            oid: oid.into(),
            mode: "100644".into(),
        }
    }

    fn package() -> Tree {
        Tree::from([
            (HEADER.into(), file("header")),
            (RECIPE.into(), file("recipe")),
            (SCRIPT.into(), file("shell")),
        ])
    }

    #[test]
    fn entry_checks_share_the_schedule_parser_and_ignore_script_arguments() {
        let root = tempfile::tempdir().unwrap();
        let selection = Changes {
            selected: [RECIPE].into(),
            retained: [SCRIPT].into(),
        };
        let row = selection
            .explain(
                "demo",
                json!({"status":"unverified"}),
                &Tree::new(),
                &package(),
                root.path(),
                &|e| {
                    assert_eq!(e.oid, "recipe");
                    Some(DATA.into())
                },
            )
            .unwrap();
        assert_eq!(row["change"], "added");
        assert_eq!(row["retained"], json!([SCRIPT]));
        assert_eq!(row["readiness"]["status"], "blocked");
        let assessment = &row["schedules"];
        assert_eq!(assessment["not_executable"], json!([SCRIPT]));
        assert_eq!(
            assessment["missing_entries"],
            json!([".agents/skills/demo/scripts/test.py"])
        );
        assert_eq!(
            assessment["added"],
            json!(["demo/direct", "demo/interpreted"])
        );
    }

    #[test]
    fn script_only_edits_review_the_whole_package_and_deletion_retires_its_tasks() {
        let root = tempfile::tempdir().unwrap();
        let before = package();
        let mut after = before.clone();
        after.get_mut(SCRIPT).unwrap().mode = "100755".into();
        let read = |_: &Entry| Some(DATA.into());
        let selection = Changes {
            selected: [SCRIPT].into(),
            retained: [".agents/skills/demo-2/private.md"].into(),
        };
        let changed = selection
            .explain("demo", json!({}), &before, &after, root.path(), &read)
            .unwrap();
        assert_eq!(
            changed["schedules"]["review"],
            json!(["demo/direct", "demo/interpreted"])
        );
        assert_eq!(changed["retained"], json!([]));
        assert_eq!(changed["executable"], json!([SCRIPT]));
        let all = Changes {
            selected: [HEADER, RECIPE, SCRIPT].into(),
            retained: BTreeSet::new(),
        };
        let gone = all
            .explain(
                "demo",
                Value::Null,
                &before,
                &Tree::new(),
                root.path(),
                &read,
            )
            .unwrap();
        assert_eq!(gone["change"], "deleted");
        assert_eq!(gone["schedules"]["removed"], changed["schedules"]["review"]);
        assert_eq!(gone["deleted"], gone["selected"]);
        assert!(gone["readiness"].is_null());
    }

    #[test]
    fn unknown_recipe_membership_never_implies_that_all_tasks_were_removed() {
        let before = package();
        let mut after = before.clone();
        after.insert(RECIPE.into(), file("invalid"));
        let read = |e: &Entry| {
            Some(if e.oid == "recipe" {
                DATA.into()
            } else {
                b"version: 12345".to_vec()
            })
        };
        let broken = schedules("demo", &before, &after, true, &read);
        assert!(broken.invalid && broken.removed.is_empty());
        let restored = schedules("demo", &after, &before, true, &read);
        assert!(restored.previous_invalid && restored.added.is_empty());
    }

    #[test]
    fn entry_paths_are_normalized_just_as_at_launch() {
        for path in ["scripts/./test.py", "./scripts//test.py"] {
            let bytes = DATA.replace("scripts/test.py", path).into_bytes();
            let impact = schedules("demo", &Tree::new(), &package(), true, &|_| {
                Some(bytes.clone())
            });
            assert!(!impact.invalid);
            assert!(
                impact
                    .missing_entries
                    .contains(".agents/skills/demo/scripts/test.py")
            );
        }
    }

    #[test]
    fn unsafe_entry_paths_are_never_displayed_as_missing_files() {
        for path in ["/private/placeholder", "../placeholder", "-c"] {
            let bytes = DATA.replace("scripts/test.py", path).into_bytes();
            let impact = schedules("demo", &Tree::new(), &package(), true, &|_| {
                Some(bytes.clone())
            });
            assert!(impact.invalid && impact.missing_entries.is_empty());
            assert!(!json!(impact).to_string().contains("placeholder"));
        }
    }

    #[test]
    fn truncated_guide_warns_even_if_the_selected_dependency_is_beyond_the_limit() {
        use std::fmt::Write;
        let mut guide = String::from("---\nname: demo\ndescription: Demo\n---\n");
        for idx in 0..130 {
            writeln!(guide, "[source](../../../tools/{idx:03}.py)").unwrap();
        }
        let mut warnings = BTreeSet::new();
        let report = inspect_guide("demo", &guide, &Tree::new(), &mut warnings);
        let selected = BTreeSet::from(["tools/129.py"]);
        assert!(Changes::relevant(&selected, ".agents/skills/demo/", &report).is_empty());
        assert!(warnings.iter().any(|w| w.contains("demo")));
    }

    #[test]
    fn directory_is_not_a_missing_file_or_an_available_check() {
        let mut tree = package();
        tree.insert(
            ".agents/skills/demo/scripts/check.py/readme".into(),
            file("entry"),
        );
        let report = readiness::inspect(
            "demo",
            "---\nname: demo\ndescription: Demo\n---\n[More](scripts)",
            |p| file_state(&tree, p),
            false,
        );
        assert_eq!(report["check"]["status"], "unverified");
        assert_eq!(report["references"][0]["status"], "unverified");
        assert_eq!(
            file_state(&tree, ".agents/skills/demo/script"),
            readiness::State::Missing
        );
    }

    #[test]
    fn custom_local_files_are_retained_only_when_not_selected() {
        use std::{fs, os::unix::fs::symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let helper = "tools/run.sh";
        let linked = "tools/symlink";
        fs::create_dir(root.join("tools")).unwrap();
        fs::write(root.join(helper), "omitted content").unwrap();
        symlink(root.join(helper), root.join(linked)).unwrap();
        let candidate = Tree::from([(HEADER.into(), file("header"))]);
        let report = readiness::inspect(
            "demo",
            "---\nname: demo\ndescription: Demo\n---\n[Run](../../../tools/run.sh) [Skip](../../../tools/symlink)",
            |p| file_state(&candidate, p),
            false,
        );
        for (selected, expected) in [(HEADER, json!([helper])), (helper, json!([]))] {
            let selection = Changes {
                selected: [selected].into(),
                retained: BTreeSet::new(),
            };
            let row = selection
                .explain(
                    "demo",
                    report.clone(),
                    &candidate,
                    &candidate,
                    root,
                    &|_| unreachable!(),
                )
                .unwrap();
            assert_eq!(row["retained"], expected);
            assert_eq!(row["readiness"]["status"], "blocked");
            assert!(!row.to_string().contains("omitted content"));
        }
    }

    #[test]
    fn review_without_impact_round_trips_byte_for_byte() {
        let old = r#"{"format":1,"binding":{"account_id":"a","connection_id":"c","local_id":"l","server":"s","workspace_id":"w"},"branch":"refs/heads/main","base":"base","head":"head","expected_tree":"tree","changes":[],"message":"m","patch":"","remaining":[],"warnings":[]}"#;
        let frozen: super::super::publish::Preview = serde_json::from_str(old).unwrap();
        assert_eq!(serde_json::to_string(&frozen).unwrap(), old);
    }
}
