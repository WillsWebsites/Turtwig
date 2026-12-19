// The personal installation owns a local, explicit list of checkout folders.
// Keep path strings as data. The chooser never runs a shell or clones a remote.
use super::{json, Context, PathPromptOptions, Value, Window, Workspace};
use serde_json::Map;
use std::path::{Path, PathBuf};

fn add(projects: &mut Map<String, Value>, path: &Path) -> Option<String> {
    let basename = path.file_name()?.to_str()?;
    let primary = path.to_str()?;
    if let Some((key, _)) = projects.iter().find(|(_, item)| {
        item["primary"]
            .as_str()
            .is_some_and(|s| Path::new(&crate::script::expand(s)) == path)
    }) {
        return Some(key.clone());
    }
    // Disambiguate two checkouts with the same folder name without changing
    // either one's existing id. Repo keys also appear in action and CLI args.
    let slug: String = basename
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "project" } else { slug };
    let mut key = slug.to_string();
    for n in 2.. {
        if !projects.contains_key(&key) {
            break;
        }
        key = format!("{slug}-{n}");
    }
    projects.insert(key.clone(), json!({"primary":primary}));
    Some(key)
}

impl Workspace {
    pub(super) fn choose_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .settings
            .get("daemon.local_projects")
            .and_then(Value::as_object)
            .is_none()
        {
            return;
        }
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add to Projects".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = chosen.await;
            let _ = this.update_in(cx, |ws, window, cx| match result {
                Ok(Ok(Some(paths))) => ws.edit_projects(paths, None, window, cx),
                Ok(Ok(None)) => (),
                _ => ws.toast("Could not open the folder chooser.", window, cx),
            });
        })
        .detach();
    }

    pub(super) fn edit_projects(
        &mut self,
        paths: Vec<PathBuf>,
        remove: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self
            .settings
            .get("daemon.local_projects")
            .and_then(Value::as_object)
        else {
            return;
        };
        let mut next = current.clone();
        let default = self.settings.text_at("daemon.default_repo", "turtwig");
        let mut selected = self
            .state
            .get("agent_repo")
            .and_then(Value::as_str)
            .unwrap_or(&default)
            .to_string();
        if let Some(key) = remove {
            if key == default || next.remove(key).is_none() {
                return;
            }
            if key == selected {
                selected = default;
            }
        } else {
            let keys: Vec<_> = paths.iter().filter_map(|p| add(&mut next, p)).collect();
            let Some(key) = keys.into_iter().next() else {
                return;
            };
            selected = key;
        }
        if next != *current {
            if let Err(err) = crate::settings::set_value(
                &["daemon".into(), "local_projects".into()],
                &Value::Object(next),
            ) {
                self.toast(format!("Could not save projects: {err}"), window, cx);
                return;
            }
            self.reload_settings(cx);
        }
        self.set_state("agent_repo".into(), json!(selected));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folder_picker_preserves_paths_and_reuses_keys() {
        let mut projects = Map::new();
        for (dir, key) in [
            ("/one/my.app", "my-app"),
            ("/two/my.app", "my-app-2"),
            ("/one/my.app", "my-app"),
            ("/my projects/Saturday Build", "Saturday-Build"),
        ] {
            assert_eq!(add(&mut projects, Path::new(dir)).as_deref(), Some(key));
            assert_eq!(projects[key]["primary"], dir);
        }
        assert_eq!(projects.len(), 3);
        assert_eq!(add(&mut projects, Path::new("/")), None);
    }
}
