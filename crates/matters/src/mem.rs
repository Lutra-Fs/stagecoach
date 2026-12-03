use serde::Deserialize;
use serde_json::Value;
use stagecoach_types::matter::Outcome;
use std::{path::PathBuf, process::Command, time::Duration};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub nmem: Option<PathBuf>,
    pub space: String,
}

impl Config {
    pub(crate) fn record(
        &self,
        store: &dyn stagecoach_types::Store,
        uid: &str,
        event: &Outcome,
        previous: Option<&str>,
    ) -> Result<String, String> {
        let call = |args: &[&str]| -> Result<Value, String> {
            let binary = self
                .nmem
                .as_ref()
                .ok_or("configure mem.nmem with a binary path")?;
            let output = stagecoach_process::run_bounded(
                Command::new(binary)
                    .env("NMEM_AGENT_ID", "stagecoach")
                    .args(["--json", "m"])
                    .args(args)
                    .args(["--space", &self.space]),
                stagecoach_process::OutputMode::Capture,
                Duration::from_secs(5),
                |result| {
                    let output = result.map_err(|e| format!("run nmem: {e}"))?;
                    if !output.status.success() {
                        return Err(format!(
                            "nmem {} failed; sync will retry this outcome",
                            args[0]
                        ));
                    }
                    Ok(output)
                },
            )?;
            serde_json::from_slice(&output.stdout)
                .map_err(|_| "nmem returned invalid JSON; check its version".into())
        };
        let found = call(&["search", uid, "-l", uid])?;
        let rows = found["memories"]
            .as_array()
            .ok_or("nmem search returned no memory list")?;
        let ids: Vec<_> = rows
            .iter()
            .filter(|r| {
                r["labels"]
                    .as_array()
                    .is_some_and(|labels| labels.iter().any(|l| l == uid))
            })
            .filter_map(|r| r["id"].as_str())
            .collect();
        let checkpoint = format!("matters.mem.add.{}.{}", self.space, event.id);
        let saved = store.get_setting(&checkpoint).map_err(|e| e.to_string())?;
        let known = saved
            .as_deref()
            .or_else(|| ids.iter().copied().find(|id| *id == event.id));
        let old = previous.filter(|id| ids.contains(id)).or_else(|| {
            ids.iter()
                .copied()
                .find(|id| Some(*id) != known && *id != event.id)
        });
        let content = format!("{}\n{}", uid, event.description);
        let new = if let Some(id) = known {
            id.to_owned()
        } else {
            let added = call(&[
                "add",
                "--id",
                &event.id,
                "--label",
                uid,
                "--importance",
                "0.6",
                "--unit-type",
                if event.decision { "decision" } else { "event" },
                &content,
            ])?;
            let new = added["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("nmem add returned no memory id; retry this outcome")?;
            store
                .put_setting(&checkpoint, new)
                .map_err(|e| e.to_string())?;
            new.to_owned()
        };
        if let Some(old) = old.filter(|old| *old != new) {
            if event.decision && !event.status_changed {
                call(&[
                    "link",
                    "add",
                    &new,
                    old,
                    "--type",
                    "related_to",
                    "--reason",
                    "Decision on the same matter",
                ])?;
            } else {
                call(&["supersede", old, &new, "--reason", "Updated matter status"])?;
            }
        }
        Ok(new.to_owned())
    }
}
