// Included by the Linux native invocation owner. Render before durable charging.
impl HostCommandOwner {
    pub(super) fn codex_prompt(
        &self,
        identity: Option<&ExecutionIdentity>,
        task: &crate::orchestration::orchestration_records::TaskRecord,
        payload: &[u8],
        live: &serde_json::Value,
    ) -> Result<Vec<u8>, HostError> {
        use super::codex_instructions::TaskRoute;
        use crate::orchestration::orchestration_records::Role;

        let route = self.task_route(&task.brief)?;
        let exposure_director = task.parent.is_none()
            && task.brief.role == Role::Director
            && matches!(route, TaskRoute::Exposure);
        let notes = self.prompt_notes(task)?;
        let rulebook = self.task_rulebook(task)?;
        let editorial_versions = self.task_editorial_versions(task)?;
        let targeted = notes.iter().any(|note| !note["anchor"]["target"].is_null());
        let active = identity.and_then(|id| {
            let editor = self.hooks.runs.get(&id.run)?.tasks.get(&id.task)?;
            let endpoint = editor.endpoint();
            let authority = endpoint.authority();
            (id.task == task.id
                && authority.project == id.project
                && authority.run == id.run
                && authority.task == id.task
                && authority.attempt == id.attempt
                && endpoint.media_read_live()
                && endpoint.matches_brief(&task.brief))
            .then_some((&id.run, editor))
        });
        let (overview, current) = if let Some((run, editor)) = active {
            // Recreating a clip can preserve every document field, including its ID.
            // Task history never folds. Only its unedited base proves the occurrence.
            let capture = targeted.then(|| editor.core().capture_state());
            let (revision, document, at_base) = match capture {
                Some(Ok(capture)) => {
                    let history = capture.snapshot.history();
                    (
                        capture.change.revision,
                        Arc::clone(&history.document),
                        history.undo.is_empty(),
                    )
                }
                Some(Err(error)) if exposure_director => {
                    return Err(kinewright_project::bundle::BundleError::Operation(error).into());
                }
                _ => {
                    let (revision, document) = self.context_snapshot(run, &task.id)?;
                    (revision, document, false)
                }
            };
            let overview = self.context_overview(run, task, revision, &document)?;
            (overview, at_base.then_some(document))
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
        let prefix =
            super::task_context::instruction_prefix(task.brief.role, route.instructions())?;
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
        if targeted
            && original.len() < limit
            && let Some(notes) = data["notes"].as_array_mut()
        {
            self.locate_prompt_notes(task, current.as_deref(), notes, exposure_director)?;
            let located = render(&data)?;
            if located.len() > limit {
                return Ok(original);
            }
            // Drop only the optional assignment if the location still fits.
            let target = &data["notes"][0]["target"];
            if exposure_director
                && data["notes"]
                    .as_array()
                    .is_some_and(|notes| notes.len() == 1)
                && target["placement"] == "same_use_and_range"
                && target["spatial"] == "exact"
                && let Some(document) = current.as_deref()
                && let Some(scope) = self.exposure_offer(
                    &task.brief,
                    document,
                    serde_json::from_value(target["clip_id"].clone())?,
                )?
            {
                data["notes"][0]["target"]["exposure_scope"] = serde_json::to_value(scope)?;
                let offered = render(&data)?;
                if offered.len() <= limit {
                    return Ok(offered);
                }
            }
            return Ok(located);
        }
        Ok(original)
    }
}
