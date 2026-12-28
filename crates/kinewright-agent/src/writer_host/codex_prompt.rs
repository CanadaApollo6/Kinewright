// Included by the Linux native invocation owner. Render before durable charging.
impl HostCommandOwner {
    pub(super) fn codex_prompt(
        &self,
        task: &crate::orchestration::orchestration_records::TaskRecord,
        payload: &[u8],
        live: &serde_json::Value,
    ) -> Result<Vec<u8>, HostError> {
        let notes = self.prompt_notes(task)?;
        let rulebook = self.task_rulebook(task)?;
        let editorial_versions = self.task_editorial_versions(task)?;
        let active = self.hooks.runs.iter().find_map(|(run, runtime)| {
            let editor = runtime.tasks.get(&task.id)?;
            editor
                .endpoint()
                .matches_brief(&task.brief)
                .then_some((run, editor))
        });
        let (overview, current) = if let Some((run, editor)) = active {
            let (revision, document) = self.context_snapshot(run, &task.id)?;
            let overview = self.context_overview(run, task, revision, &document)?;
            (overview, (!editor.had_approved_edit()).then_some(document))
        } else {
            (
                serde_json::json!({"omitted":true,"reason":"task Core unavailable","read_route":"get_timeline_state"}),
                None,
            )
        };
        let mut data = serde_json::json!({
            "live":live, "task":task.id, "brief":task.brief, "notes":notes,
            "rulebook":rulebook, "editorial_versions":editorial_versions, "overview":overview,
            "payload":std::str::from_utf8(payload).map_err(refused)?,
        });
        let prefix = super::task_context::application_prefix(task.brief.role)?;
        let render = |data: &serde_json::Value| -> Result<Vec<u8>, HostError> {
            let mut bytes = prefix.clone();
            serde_json::to_writer(&mut bytes, data)?;
            bytes.push(b'}');
            Ok(bytes)
        };
        // Keep the original packet intact at the limit. Never choose which
        // submitted notes to include based on their position in the batch.
        let original = render(&data)?;
        let limit = crate::job_guardian::protocol::INPUT_BYTES;
        if original.len() < limit
            && let Some(notes) = data["notes"].as_array_mut()
            && notes.iter().any(|note| !note["anchor"]["target"].is_null())
        {
            self.locate_prompt_notes(task, current.as_deref(), notes)?;
            let located = render(&data)?;
            if located.len() <= limit {
                return Ok(located);
            }
        }
        Ok(original)
    }
}
