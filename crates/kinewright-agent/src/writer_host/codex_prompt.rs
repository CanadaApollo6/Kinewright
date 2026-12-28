// Included by the Linux native invocation owner. Render before durable charging.
impl HostCommandOwner {
    pub(super) fn codex_prompt(
        &self,
        task: &crate::orchestration::orchestration_records::TaskRecord,
        payload: &[u8],
        live: &serde_json::Value,
    ) -> Result<Vec<u8>, HostError> {
        let mut notes = self.prompt_notes(task)?;
        let rulebook = self.task_rulebook(task)?;
        let editorial_versions = self.task_editorial_versions(task)?;
        let active = self.hooks.runs.iter().find_map(|(run, runtime)| {
            let editor = runtime.tasks.get(&task.id)?;
            editor
                .endpoint()
                .matches_brief(&task.brief)
                .then_some((run, editor))
        });
        let overview = if let Some((run, editor)) = active {
            let (revision, document) = self.context_snapshot(run, &task.id)?;
            if !editor.had_approved_edit() {
                self.locate_prompt_notes(task, &document, &mut notes)?;
            }
            self.context_overview(run, task, revision, &document)?
        } else {
            serde_json::json!({"omitted":true,"reason":"task Core unavailable","read_route":"get_timeline_state"})
        };
        let mut prefix = super::task_context::application_prefix(task.brief.role)?;
        prefix.extend(serde_json::to_vec(&serde_json::json!({"live":live,"task":task.id,"brief":task.brief,"notes":notes,"rulebook":rulebook,"editorial_versions":editorial_versions,"overview":overview,"payload":std::str::from_utf8(payload).map_err(refused)?}))?);
        prefix.push(b'}');
        Ok(prefix)
    }
}
