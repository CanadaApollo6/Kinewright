use std::{collections::BTreeMap, sync::Arc};

use eframe::egui;
use kinewright_core::{
    AssetId, ClipId, Effect, EffectId, IncidentId, IncidentOutcome, IncidentState, IncidentSubject,
    LabelIncident, MediaKind, Operation, ParamValue, RecoveryKind, TimeCode, Track, TrackKind,
};

use crate::{
    app::KinewrightApp,
    color_ui::{
        ASSUME_SDR_REC709_TOOLTIP, SourceColorDisplay, assume_sdr_rec709_operation,
        source_color_display,
    },
    icons::{self, Icon},
    incident_ui::{
        CardLoadedFlags, CardPress, append_investigating_rows, card_action_outcome, incident_card,
        revert_available_for_asset, show_incident_card, show_proposal_card,
    },
    investigator::{ProposalAction, proposal_card_with_reinvestigate, shows_proposal_card},
    media_workflow::{paint_source_status, source_display_state},
    theme::{self, color, radius, size, space, type_size},
    timeline_ui::format_timecode,
};

pub(crate) fn dropped_paths(ctx: &egui::Context) -> Vec<std::path::PathBuf> {
    ctx.input(|input| {
        input
            .raw
            .dropped_files
            .iter()
            .filter_map(|file| file.path.clone())
            .collect()
    })
}

const AUDIO_EXTENSIONS: &[&str] = &["wav", "mp3", "flac", "ogg", "m4a", "aac"];

impl KinewrightApp {
    pub(crate) fn choose_sound_for_bin(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Audio", AUDIO_EXTENSIONS)
            .pick_file()
        {
            self.probe_media_path(path, crate::app::ImportSource::SoundForBin);
        }
    }

    pub(crate) fn choose_media(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Video", &["mp4", "mov", "mkv", "webm", "avi"])
            .add_filter("Audio", AUDIO_EXTENSIONS)
            .add_filter("Stills", &["png", "jpg", "jpeg", "webp", "bmp", "tiff"])
            .add_filter("3D models", &["glb", "GLB"])
            .add_filter("Blender", &["blend", "BLEND"])
            .pick_file()
        else {
            return;
        };
        self.import_media_path(path);
    }

    /// File dialog, drop and /import all leave model placement to a card drag.
    pub(crate) fn import_media_path(&mut self, path: std::path::PathBuf) {
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("blend"))
        {
            self.import_blender(path);
            return;
        }
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("glb"))
        {
            self.import_model(path);
            return;
        }
        if self.focused().ja1_job.is_some() {
            self.status = format!(
                "A Studio operation is in progress. Import {} again when it finishes.",
                path.display()
            );
            return;
        }
        if self.focused().ja1.is_some() {
            self.start_ja1(crate::ja1_attachment::Action::ImportMedia(path));
            return;
        }
        self.probe_media_path(path, crate::app::ImportSource::External);
    }

    fn probe_media_path(&mut self, path: std::path::PathBuf, source: crate::app::ImportSource) {
        self.status = format!("Probing {}…", path.display());
        let session_id = self.focused().id;
        let media = Arc::clone(&self.focused().analysis());
        let result_tx = self.probe_tx.clone();
        self.spawn_media_worker("kinewright-probe", move || {
            let result = media.probe(&path);
            let _ = result_tx.send((session_id, path, result, source));
        })
        .expect("failed to spawn media probe worker");
    }

    /// Files dropped anywhere on the window import into the focused project -
    /// the media column is optional, not a prerequisite for getting footage in.
    pub(crate) fn import_dropped_files(&mut self, ctx: &egui::Context) {
        for path in dropped_paths(ctx) {
            if crate::interchange_ui::classify_open_path(&path)
                == crate::interchange_ui::OpenPath::Timeline
            {
                self.open_interchange(path, ctx);
                continue;
            }
            if crate::media_workflow::is_cube_lut_path(&path) {
                let clip = self.selected_media_clip();
                self.start_lut_import(
                    path,
                    crate::media_workflow::LutImportIntent::Apply {
                        clip,
                        stage: kinewright_core::ColorStage::Look,
                    },
                );
                continue;
            }
            self.import_media_path(path);
        }
    }

    pub(crate) fn add_asset_to_timeline(&mut self, asset_id: AssetId) {
        self.add_asset_to_timeline_for(self.focused_project, asset_id);
    }

    pub(crate) fn add_asset_to_timeline_for(&mut self, project_index: usize, asset_id: AssetId) {
        let Some(project) = self.projects.get(project_index) else {
            return;
        };
        if project.ja1_read_only() {
            self.status = "Adding media is paused while the save or recovery is resolved.".into();
            return;
        }
        let Some(asset) = project.document.asset(asset_id).cloned() else {
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Asset(asset_id),
                format!("Asset {asset_id} no longer exists"),
            );
            return;
        };
        let clip_start = project.view().duration;
        let (mut operations, document) = first_track_in_shot(project, asset.kind);
        if asset.kind == MediaKind::Image {
            // MO1 R25: a still lands as a 5 s freeze with the R10 fit baked in.
            match still_placement_operations(&document, &asset) {
                Ok(placement) => {
                    operations.extend(placement);
                    if let Err(error) = self.projects[project_index]
                        .send_manual_command(kinewright_core::Command::DoBatch(operations))
                    {
                        self.note_manual_send_error(
                            error,
                            IncidentSubject::Asset(asset.id),
                            "Core actor stopped while adding a still",
                        );
                    }
                }
                Err(error) => self.note_label(
                    LabelIncident::Operations,
                    IncidentSubject::Asset(asset.id),
                    error,
                ),
            }
            self.projects[project_index].position = clip_start;
            self.projects[project_index].cue_source_asset(asset_id);
            return;
        }
        if asset.kind == MediaKind::AudioVideo {
            if self.add_audio_video_asset_to_timeline(project_index, &asset, &document, operations)
            {
                self.projects[project_index].position = clip_start;
            }
            self.projects[project_index].cue_source_asset(asset_id);
            return;
        }
        let Some(track_id) = document
            .tracks
            .iter()
            .find(|track| asset.kind.supports(track.kind))
            .map(|track| track.id)
        else {
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Asset(asset_id),
                format!("No compatible track exists for {}", asset.name),
            );
            return;
        };
        let operation = Operation::AddClip {
            track: track_id,
            asset: asset.id,
            at: clip_start,
            source: TimeCode::ZERO..asset.duration,
        };
        let command = if operations.is_empty() {
            kinewright_core::Command::Do(operation)
        } else {
            operations.push(operation);
            kinewright_core::Command::DoBatch(operations)
        };
        if let Err(error) = self.projects[project_index].send_manual_command(command) {
            self.note_manual_send_error(
                error,
                IncidentSubject::Asset(asset_id),
                "Core actor stopped while adding media",
            );
        }
        self.projects[project_index].position = clip_start;
        self.projects[project_index].cue_source_asset(asset_id);
    }

    fn add_audio_video_asset_to_timeline(
        &mut self,
        project_index: usize,
        asset: &kinewright_core::MediaAsset,
        document: &kinewright_core::Document,
        mut operations: Vec<Operation>,
    ) -> bool {
        match audio_video_placement_operations(document, asset) {
            Ok(placement) => {
                operations.extend(placement);
                if let Err(error) = self.projects[project_index]
                    .send_manual_command(kinewright_core::Command::DoBatch(operations))
                {
                    self.note_manual_send_error(
                        error,
                        IncidentSubject::Asset(asset.id),
                        "Core actor stopped while adding A/V media",
                    );
                    false
                } else {
                    true
                }
            }
            Err(error) => {
                self.note_label(
                    LabelIncident::Operations,
                    IncidentSubject::Asset(asset.id),
                    error,
                );
                false
            }
        }
    }

    fn particle_menu(&mut self, ui: &mut egui::Ui) {
        let menu = ui.menu_button("Add particles", |ui| {
            for preset in kinewright_core::ParticlePreset::ALL {
                let item = ui.button(preset.label());
                crate::mixer_ui::record_strip_rect(preset.label(), item.rect);
                if item.clicked() {
                    let session = self.focused();
                    let at = session.position;
                    let plan =
                        crate::shapes_ui::add_layer(session.view(), at, |track, duration| {
                            Operation::AddParticleClip {
                                track,
                                timeline_start: at,
                                duration,
                                preset,
                                effects: Vec::new(),
                            }
                        });
                    if self.send_paste(plan.map_err(Into::into), None) {
                        self.focused_mut().shapes.stop();
                        self.close_viewer_tool();
                        self.status = format!("Adding {}…", preset.label().to_lowercase());
                    }
                    ui.close();
                }
            }
        });
        crate::mixer_ui::record_strip_rect("Add particles", menu.response.rect);
    }

    // The media-bin immediate-mode pass keeps filtering, selection, and actions together.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn media_bin(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Media");
            let catalog = &self.focused().document.catalog;
            if !catalog.is_empty() {
                ui.colored_label(
                    color::TEXT_MUTED,
                    format!(
                        "{} bins · {} string-outs · {} sync groups",
                        catalog.bins.len(),
                        catalog.string_outs.len(),
                        catalog.sync_groups.len()
                    ),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("Refresh")
                    .on_hover_text("Recheck media files and source fingerprints")
                    .clicked()
                {
                    self.refresh_media_statuses_for_focused_project();
                }
                if ui
                    .small_button("Cache")
                    .on_hover_text("Inspect preview and derived-media caches")
                    .clicked()
                {
                    self.open_media_cache_dialog(ui.ctx());
                }
                let button =
                    egui::Button::image_and_text(Icon::Import.image(size::ICON_MD), "Import")
                        .image_tint_follows_text_color(true)
                        .corner_radius(radius::SM);
                if ui.add(button).on_hover_text("Import media…").clicked() {
                    self.choose_media();
                }
            });
        });
        ui.add_space(space::ONE);
        ui.separator();
        ui.add_space(space::ONE);
        ui.horizontal_wrapped(|ui| {
            self.particle_menu(ui);
            self.blender_setup_button(ui);
        });
        self.color_settings(ui, None);
        self.source_monitor_controls(ui);
        self.shot_list(ui);
        if self.focused().document.media_pool.is_empty()
            && self.focused().document.model_assets.is_empty()
            && self.focused().document.blender_scenes.is_empty()
        {
            ui.vertical_centered(|ui| {
                ui.add_space(space::EIGHT);
                ui.add(Icon::Filmstrip.image(32.0).tint(color::TEXT_MUTED));
                ui.add_space(space::TWO);
                ui.label("No media imported");
                ui.colored_label(color::TEXT_MUTED, "Import a clip to begin editing.");
            });
            return;
        }
        let assets = self.focused().document.media_pool.clone();
        let assets = assets
            .into_iter()
            .map(|asset| {
                let status = self.media_status_for_asset(&asset);
                (asset, status)
            })
            .collect::<Vec<_>>();
        let media = Arc::clone(&self.focused().analysis());
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.synced_cameras_list(ui);
                self.model_cards(ui);
                self.blender_cards(ui);
                for (asset, status) in assets {
                    let source_state = source_display_state(status.as_ref());
                    let selected = self.focused_mut().selected_asset == Some(asset.id)
                        || self.multicam.picked(asset.id);
                    let response = theme::card_frame(selected).show(ui, |ui| {
                        let width = ui.available_width().max(120.0);
                        let height = (width * 9.0 / 16.0).clamp(72.0, 126.0);
                        let (thumbnail_rect, thumbnail_response) =
                            ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
                        ui.painter()
                            .rect_filled(thumbnail_rect, radius::SM, color::MEDIA_SHADOW);
                        if ui.clip_rect().intersects(thumbnail_rect)
                            && !source_state.blocks_preview()
                            && matches!(asset.kind, MediaKind::Video | MediaKind::AudioVideo)
                        {
                            if let Some(texture) = self.visual_cache.thumbnail(
                                media.as_ref(),
                                &asset,
                                TimeCode::ZERO,
                                256,
                            ) {
                                ui.painter().image(
                                    texture.id(),
                                    thumbnail_rect,
                                    egui::Rect::from_min_max(
                                        egui::Pos2::ZERO,
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    color::MEDIA_TINT_78,
                                );
                            }
                        } else {
                            Icon::Waveform.image(28.0).tint(color::TEXT_MUTED).paint_at(
                                ui,
                                egui::Rect::from_center_size(
                                    thumbnail_rect.center(),
                                    egui::vec2(28.0, 28.0),
                                ),
                            );
                        }
                        if source_state.blocks_preview() {
                            ui.painter().rect_filled(
                                thumbnail_rect,
                                radius::SM,
                                egui::Color32::from_black_alpha(150),
                            );
                            ui.painter().text(
                                thumbnail_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                source_state.label(),
                                theme::semibold(type_size::CAPTION),
                                color::STATUS_DANGER,
                            );
                        }
                        let duration = format_timecode(asset.duration, asset.fps);
                        let duration_size = egui::vec2(76.0, 18.0);
                        let badge = egui::Rect::from_min_size(
                            thumbnail_rect.right_bottom()
                                - duration_size
                                - egui::vec2(space::ONE, space::ONE),
                            duration_size,
                        );
                        ui.painter()
                            .rect_filled(badge, radius::XS, color::MEDIA_SCRIM_78);
                        ui.painter().text(
                            badge.center(),
                            egui::Align2::CENTER_CENTER,
                            duration,
                            egui::FontId::new(type_size::CAPTION, egui::FontFamily::Monospace),
                            color::TEXT_PRIMARY,
                        );
                        ui.add_space(space::ONE);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new(&asset.name)
                                        .font(theme::semibold(type_size::BODY)),
                                );
                                ui.colored_label(color::TEXT_MUTED, asset_metadata(&asset));
                                paint_source_status(ui, source_state);
                                if source_state.blocks_preview() {
                                    ui.colored_label(
                                        color::STATUS_DANGER,
                                        source_state.description(),
                                    );
                                }
                                if let Some(display) = source_color_display(
                                    &asset,
                                    &self.focused().document.color_context.management,
                                ) {
                                    source_color_label(ui, display);
                                }
                                if let Some(bin) = self
                                    .focused()
                                    .document
                                    .catalog
                                    .bins
                                    .iter()
                                    .find(|bin| bin.assets.contains(&asset.id))
                                {
                                    ui.colored_label(
                                        color::TEXT_MUTED,
                                        format!("BIN · {}", bin.name),
                                    );
                                }
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if icons::button(ui, Icon::Add, "Add to timeline").clicked() {
                                        self.add_asset_to_timeline(asset.id);
                                    }
                                },
                            );
                        });
                        thumbnail_response
                    });
                    theme::paint_raised_lighting(
                        ui.painter(),
                        response.response.rect,
                        radius::px(radius::MD),
                    );
                    let card_response = ui.interact(
                        response.response.rect,
                        ui.make_persistent_id(("media-card", asset.id.0)),
                        egui::Sense::click(),
                    );
                    if (card_response.clicked() || response.inner.clicked())
                        && !self.pick_for_sync(asset.id, ui.input(|input| input.modifiers.ctrl))
                    {
                        self.select_source_asset(asset.id);
                    }
                    ui.add_space(space::ONE);
                }
            });
    }

    fn select_source_asset(&mut self, asset_id: AssetId) {
        self.focused_mut().cue_source_asset(asset_id);
    }

    fn source_monitor_controls(&mut self, ui: &mut egui::Ui) {
        let Some(asset_id) = self.focused().selected_asset else {
            return;
        };
        let Some(asset) = self.focused().document.asset(asset_id).cloned() else {
            return;
        };
        theme::card_frame(true).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("SOURCE").font(theme::semibold(type_size::CAPTION)));
                ui.colored_label(color::TEXT_MUTED, &asset.name);
            });
            let status = self.media_status_for_asset(&asset);
            let source_state = source_display_state(status.as_ref());
            ui.horizontal(|ui| {
                paint_source_status(ui, source_state);
                if ui
                    .button("Relink…")
                    .on_hover_text("Choose a replacement and verify its source fingerprint")
                    .clicked()
                {
                    self.choose_relink_for_asset(asset.id);
                }
            });
            ui.colored_label(
                if source_state.blocks_preview() {
                    color::STATUS_DANGER
                } else {
                    color::TEXT_MUTED
                },
                source_state.description(),
            );
            if crate::sound_cue_ui::sound_cue_button(ui, &asset) {
                self.open_sound_cue_dialog(asset.id);
            }
            if let Some(display) =
                source_color_display(&asset, &self.focused().document.color_context.management)
            {
                self.color_settings(ui, Some(&asset));
                source_color_label(ui, display);
                if ui
                    .button("Assume SDR Rec.709 metadata")
                    .on_hover_text(ASSUME_SDR_REC709_TOOLTIP)
                    .clicked()
                {
                    self.send_operation(assume_sdr_rec709_operation(&asset));
                }
            }
            // IN1 §5.3 rule 33: the incident card sits beside the asset, under
            // the source-colour line. Placement is untested; the pure view is
            // the tested thing.
            self.show_asset_incidents(ui, asset.id);
            let session = self.focused();
            let video_route = session
                .source_video_target
                .map_or_else(|| "off".to_owned(), |track| format!("V → {track}"));
            let audio_route = session
                .source_audio_target
                .map_or_else(|| "off".to_owned(), |track| format!("A → {track}"));
            ui.colored_label(
                color::TEXT_MUTED,
                format!(
                    "Source viewer · frame {} · In {} · Out {} · {video_route} · {audio_route}",
                    session.source_position, session.source_in, session.source_out
                ),
            );
            ui.colored_label(
                color::TEXT_MUTED,
                "Insert and overwrite are available in the Source viewer.",
            );
        });
        ui.add_space(space::ONE);
    }

    /// Draw the focused project's live incident cards for one asset and send
    /// the recovery the person presses (IN1 §5.3 rule 33, §5.4 rule 34).
    ///
    /// Only incidents with something left to say are drawn: open ones, and
    /// applied ones offering **Revert to probed description**. A reverted or
    /// explained incident's story is over — its outcome is recorded and its
    /// audit line is in the log — so it takes no more wall space. At most one
    /// press is sent per frame.
    /// One frame fn past clippy's 100 lines: the per-incident loaded
    /// flags plus the Investigate press ride beside the existing
    /// Re-investigate plumbing rather than split across single-call
    /// helpers.
    #[allow(clippy::too_many_lines)]
    fn show_asset_incidents(&mut self, ui: &mut egui::Ui, asset_id: AssetId) {
        let project_index = self.focused_project;
        let investigating = self.investigating_card_for_project(project_index);
        let session_pairs = self.investigator_session_pairs_for_project(project_index);
        let (pressed, reinvestigate, investigate, mute, proposal_press) = {
            let handle = Arc::clone(&self.focused().incidents);
            let log = handle
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut pressed: Option<(IncidentId, Operation, IncidentOutcome)> = None;
            let mut reinvestigate = None;
            let mut investigate = None;
            let mut mute = None;
            let mut proposal_press = None;
            // `IN1b` §5.5 rule 31: the `==` is deliberate and stays. After
            // Part B every subject kind opens incidents, and the Media panel
            // shows exactly the ones that belong beside an asset; every other
            // subject reaches the person through the badge-anchored Incidents
            // panel, which lists them all. The compiler cannot ask about this
            // comparison — it still compiles against a seven-variant
            // `IncidentSubject` — so the filter says so in words.
            for incident in log.all().filter(|incident| {
                incident.subject == IncidentSubject::Asset(asset_id)
                    && (incident.state.is_open()
                        || incident.state == IncidentState::Resolved(IncidentOutcome::Applied))
            }) {
                // `IN1b` §5.5 rule 28: colour is the one code that ships a
                // revert, and its condition is the asset still carrying the
                // assumption the revert would take back.
                let revert_available =
                    revert_available_for_asset(&self.focused().document, asset_id);
                let session = self.focused();
                let flags = CardLoadedFlags {
                    is_loaded_open: session.loaded_open_ids.contains(&incident.id),
                    eligible: self.investigator_session_eligible(
                        project_index,
                        incident.id,
                        incident.code,
                        incident.subject,
                    ),
                    subject_missing: session.subject_missing.contains(&incident.id),
                    earlier_session: session.loaded_ids.contains(&incident.id),
                    loaded_wall_millis: session.loaded_walls.get(&incident.id).copied().flatten(),
                };
                let mut view = incident_card(incident, revert_available, &flags);
                if let Some(card) = investigating
                    && card.id == incident.id
                {
                    append_investigating_rows(&mut view, &card);
                }
                match show_incident_card(ui, &view) {
                    Some(CardPress::Action(index)) => {
                        let action = &view.actions[index];
                        if let RecoveryKind::Operation(operation) = &action.recovery.kind {
                            pressed = Some((
                                incident.id,
                                operation.clone(),
                                card_action_outcome(incident, action),
                            ));
                            break;
                        }
                    }
                    Some(CardPress::Reinvestigate) => {
                        reinvestigate = Some(incident.id);
                        break;
                    }
                    Some(CardPress::Investigate) => {
                        investigate = Some(incident.id);
                        break;
                    }
                    Some(CardPress::NeverInvestigate) => {
                        mute = Some(incident.code);
                        break;
                    }
                    None => {}
                }
                if shows_proposal_card(incident)
                    && let Some(proposal) = incident.proposal.as_ref()
                {
                    let view = proposal_card_with_reinvestigate(
                        incident,
                        proposal,
                        session_pairs.can_reinvestigate(
                            incident.id,
                            incident.code,
                            incident.subject,
                        ),
                    );
                    if let Some(action) = show_proposal_card(ui, &view) {
                        proposal_press = Some((incident.id, action));
                        break;
                    }
                }
            }
            (pressed, reinvestigate, investigate, mute, proposal_press)
        };
        if let Some((id, operation, outcome)) = pressed {
            self.send_incident_recovery(project_index, id, operation, outcome);
        }
        if let Some(id) = reinvestigate {
            self.reinvestigate(project_index, id);
        }
        if let Some(id) = investigate {
            self.investigate(project_index, id);
        }
        if let Some(code) = mute {
            self.mute_investigator_code(project_index, code);
        }
        if let Some((id, action)) = proposal_press {
            match action {
                ProposalAction::Approve => {
                    self.approve_investigator_proposal(project_index, id);
                }
                ProposalAction::Reject => {
                    self.reject_investigator_proposal(project_index, id);
                }
                ProposalAction::Reinvestigate => {
                    self.reinvestigate(project_index, id);
                }
            }
        }
    }
}

/// A new shot has no tracks. The track the first media of its kind goes on, and
/// the timeline with that track in it.
fn first_track_in_shot(
    project: &crate::project::ProjectSession,
    kind: MediaKind,
) -> (Vec<Operation>, Arc<kinewright_core::Document>) {
    let view = Arc::clone(project.view());
    let track_kind = if kind == MediaKind::Audio {
        TrackKind::Audio
    } else {
        TrackKind::Video
    };
    if view.timeline_id() == kinewright_core::MAIN_TIMELINE
        || view.tracks.iter().any(|track| track.kind == track_kind)
    {
        return (Vec::new(), view);
    }
    let Ok(id) = view.next_track_id() else {
        return (Vec::new(), view);
    };
    let track = Operation::AddTrack {
        track: Track {
            id,
            kind: track_kind,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    };
    let mut with_track = kinewright_core::Document::clone(&view);
    match track.apply(&mut with_track) {
        Ok(()) => (vec![track], Arc::new(with_track)),
        // Core gives the same refusal to the placement that follows.
        Err(_) => (Vec::new(), view),
    }
}

fn audio_video_placement_operations(
    document: &kinewright_core::Document,
    asset: &kinewright_core::MediaAsset,
) -> Result<Vec<Operation>, String> {
    let video_track = document
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .map(|track| track.id)
        .ok_or_else(|| format!("No video track exists for {}", asset.name))?;
    let mut operations = Vec::new();
    let audio_track = if let Some(track) = document
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Audio)
    {
        track.id
    } else {
        let track_id = document
            .next_track_id()
            .map_err(|_| "Track id space is exhausted")?;
        operations.push(Operation::AddTrack {
            track: Track {
                id: track_id,
                kind: TrackKind::Audio,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        });
        track_id
    };
    let first_clip = document
        .next_clip_id()
        .map_err(|_| "Clip id space is exhausted")?;
    let second_clip = first_clip
        .0
        .checked_add(1)
        .map(ClipId)
        .ok_or("Clip id space is exhausted")?;
    let at = document.duration;
    let source = TimeCode::ZERO..asset.duration;
    operations.extend([
        Operation::AddClip {
            track: video_track,
            asset: asset.id,
            at,
            source: source.clone(),
        },
        Operation::AddClip {
            track: audio_track,
            asset: asset.id,
            at,
            source,
        },
        Operation::LinkClips {
            clips: vec![first_clip, second_clip],
        },
    ]);
    Ok(operations)
}

/// MO1 R25: the two operations a still import sends — a 5 s freeze at the
/// timeline end, then a transform with the R10 fit baked in (neutral when the
/// still has no probed dimensions, never a refusal).
fn still_placement_operations(
    document: &kinewright_core::Document,
    asset: &kinewright_core::MediaAsset,
) -> Result<Vec<Operation>, &'static str> {
    let track = document
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .map(|track| track.id)
        .ok_or("No video track exists for the still")?;
    let clip = document
        .next_clip_id()
        .map_err(|_| "Clip id space is exhausted")?;
    let nominal = i64::from(crate::timeline_ui::nominal_fps(document.fps).max(1));
    let (fit_x, fit_y, fit_fine) = asset.resolution.map_or((100, 100, 10_000), |still| {
        kinewright_core::scale_to_frame_fit(still, document.resolution)
    });
    let descriptor =
        kinewright_core::effect_descriptor("transform").ok_or("The transform effect is missing")?;
    let mut parameters: BTreeMap<String, ParamValue> = descriptor
        .parameters
        .iter()
        .map(|parameter| {
            (
                parameter.name.to_owned(),
                ParamValue::Integer(parameter.neutral),
            )
        })
        .collect();
    for (name, baked) in [
        ("scale_x_percent", fit_x),
        ("scale_y_percent", fit_y),
        ("scale_fine_hundredths", fit_fine),
    ] {
        parameters.insert(name.to_owned(), ParamValue::Integer(baked));
    }
    Ok(vec![
        Operation::AddFreezeFrame {
            track,
            at: document.duration,
            duration: TimeCode(5 * nominal),
            asset: asset.id,
            source_frame: TimeCode::ZERO,
        },
        Operation::AddEffect {
            clip,
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "transform".to_owned(),
                parameters,
                keyframes: BTreeMap::new(),
            },
        },
    ])
}

fn asset_metadata(asset: &kinewright_core::MediaAsset) -> String {
    let kind = match asset.kind {
        MediaKind::Video => "VIDEO",
        MediaKind::Audio => "AUDIO",
        MediaKind::AudioVideo => "A/V",
        MediaKind::Image => "STILL",
    };
    let resolution = asset
        .resolution
        .map(|(width, height)| format!(" · {width}×{height}"))
        .unwrap_or_default();
    format!(
        "{kind}{resolution} · {}/{} fps",
        asset.fps.numerator(),
        asset.fps.denominator()
    )
}

fn source_color_label(ui: &mut egui::Ui, display: SourceColorDisplay) {
    let text_color = if display.blocking {
        color::STATUS_DANGER
    } else if display.warning {
        color::STATUS_WARNING
    } else {
        color::TEXT_MUTED
    };
    ui.add(egui::Label::new(egui::RichText::new(display.summary).color(text_color)).wrap());
}

/// R2's review hook: the still-placement builder for the scenario tests.
/// Above `mod tests` so no item trails the test module.
#[cfg(test)]
pub(crate) fn tests_still_placement(
    document: &kinewright_core::Document,
    asset: &kinewright_core::MediaAsset,
) -> Result<Vec<Operation>, &'static str> {
    still_placement_operations(document, asset)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use kinewright_core::{Document, MediaAsset, Rational, TrackId};

    use super::*;

    #[test]
    fn audio_video_placement_creates_audio_track_and_links_both_clips() {
        let fps = Rational::new(30, 1).unwrap();
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(4),
            path: PathBuf::from("interview.mp4"),
            name: "interview.mp4".to_owned(),
            duration: TimeCode(90),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        let document = Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
            composites: Vec::new(),
            opened: None,
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            }],
            media_pool: vec![asset.clone()],
            markers: Vec::new(),
            fps,
            resolution: (1_920, 1_080),
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
            duration: TimeCode::ZERO,
        };
        assert_eq!(
            audio_video_placement_operations(&document, &asset).unwrap(),
            vec![
                Operation::AddTrack {
                    track: Track {
                        id: TrackId(2),
                        kind: TrackKind::Audio,
                        name: None,
                        sync_lock: true,
                        clips: Vec::new(),
                    },
                },
                Operation::AddClip {
                    track: TrackId(1),
                    asset: AssetId(4),
                    at: TimeCode::ZERO,
                    source: TimeCode::ZERO..TimeCode(90),
                },
                Operation::AddClip {
                    track: TrackId(2),
                    asset: AssetId(4),
                    at: TimeCode::ZERO,
                    source: TimeCode::ZERO..TimeCode(90),
                },
                Operation::LinkClips {
                    clips: vec![ClipId(1), ClipId(2)],
                },
            ]
        );
    }

    fn still_document(fps: Rational, frame: (u32, u32)) -> Document {
        Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
            composites: Vec::new(),
            opened: None,
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            }],
            media_pool: Vec::new(),
            markers: Vec::new(),
            fps,
            resolution: frame,
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
            duration: TimeCode::ZERO,
        }
    }

    fn still_asset(id: u64, still: (u32, u32)) -> MediaAsset {
        MediaAsset {
            remote_locator: None,
            id: AssetId(id),
            path: PathBuf::from(format!("still{id}.png")),
            name: format!("still{id}.png"),
            duration: TimeCode(1),
            fps: Rational::default(),
            kind: MediaKind::Image,
            resolution: Some(still),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }
    }

    /// MO1 R25: a still lands as a 5 s freeze with the R10 fit baked into a
    /// transform — a square still in a square frame bakes neutral.
    #[test]
    fn still_placement_builds_freeze_with_baked_fit() {
        let fps = Rational::new(30, 1).unwrap();
        let asset = still_asset(4, (100, 100));
        let mut document = still_document(fps, (100, 100));
        document.media_pool.push(asset.clone());
        let operations = still_placement_operations(&document, &asset).unwrap();
        assert_eq!(operations.len(), 2);
        assert_eq!(
            operations[0],
            Operation::AddFreezeFrame {
                track: TrackId(1),
                at: TimeCode::ZERO,
                duration: TimeCode(150),
                asset: AssetId(4),
                source_frame: TimeCode::ZERO,
            }
        );
        let Operation::AddEffect { clip, effect } = &operations[1] else {
            panic!("second op adds the baked transform: {:?}", operations[1]);
        };
        assert_eq!(*clip, ClipId(1));
        assert_eq!(effect.name, "transform");
        for (name, expected) in [
            ("scale_x_percent", 100),
            ("scale_y_percent", 100),
            ("scale_fine_hundredths", 10_000),
        ] {
            assert_eq!(
                effect.parameters.get(name),
                Some(&kinewright_core::ParamValue::Integer(expected)),
                "{name} bakes neutral for a matching square"
            );
        }
        // The uniform master stays 100: Ken Burns ramps it (R10).
        assert_eq!(
            effect.parameters.get("scale_percent"),
            Some(&kinewright_core::ParamValue::Integer(100))
        );
        // The pair applies as one batch: a held frame carrying the fit.
        kinewright_core::apply_batch(&mut document, &operations).unwrap();
        let clip = &document.tracks[0].clips[0];
        assert!(matches!(
            clip.content,
            kinewright_core::ClipContent::Freeze(_)
        ));
        assert_eq!(clip.effects.len(), 1);
    }

    /// MO1 R25: a wide still in a square frame shrinks the non-limiting axis
    /// — the exact R10 ratio, not a stretch.
    #[test]
    fn still_placement_bakes_landscape_ratio() {
        let fps = Rational::new(24, 1).unwrap();
        let asset = still_asset(7, (100, 50));
        let mut document = still_document(fps, (100, 100));
        document.media_pool.push(asset.clone());
        let operations = still_placement_operations(&document, &asset).unwrap();
        assert_eq!(
            operations[0],
            Operation::AddFreezeFrame {
                track: TrackId(1),
                at: TimeCode::ZERO,
                duration: TimeCode(120),
                asset: AssetId(7),
                source_frame: TimeCode::ZERO,
            }
        );
        let Operation::AddEffect { effect, .. } = &operations[1] else {
            panic!("second op adds the baked transform: {:?}", operations[1]);
        };
        for (name, expected) in [
            ("scale_x_percent", 100),
            ("scale_y_percent", 50),
            ("scale_fine_hundredths", 10_000),
        ] {
            assert_eq!(
                effect.parameters.get(name),
                Some(&kinewright_core::ParamValue::Integer(expected)),
                "{name} carries the 2:1 fit"
            );
        }
    }

    /// N5 K2: a 3:2 still's baked fit survives every animated preset — each
    /// move starts from the bake, never from neutral.
    #[test]
    fn animated_presets_start_from_a_3_to_2_bake() {
        for preset in [
            kinewright_agent::MotionPreset::PushIn,
            kinewright_agent::MotionPreset::PullOut,
            kinewright_agent::MotionPreset::KenBurns,
        ] {
            let fps = Rational::new(30, 1).unwrap();
            let asset = still_asset(4, (150, 100));
            let mut document = still_document(fps, (100, 100));
            document.media_pool.push(asset.clone());
            let placed = still_placement_operations(&document, &asset).unwrap();
            kinewright_core::apply_batch(&mut document, &placed).unwrap();
            let baked = match document.tracks[0].clips[0].effects[0]
                .parameters
                .get("scale_fine_hundredths")
            {
                Some(kinewright_core::ParamValue::Integer(value)) => *value,
                other => panic!("{other:?}"),
            };
            assert_ne!(baked, 10_000, "a 3:2 still bakes a non-neutral fine");
            let plan = kinewright_agent::plan_motion(
                &document,
                kinewright_core::TimelineRevision(0),
                &kinewright_agent::MotionPlanArgs {
                    expected_revision: kinewright_core::TimelineRevision(0),
                    clip_id: document.tracks[0].clips[0].id,
                    preset,
                    replace: false,
                },
            )
            .unwrap();
            kinewright_core::apply_batch(&mut document, &plan.operations).unwrap();
            let first = document.tracks[0].clips[0].effects[0]
                .keyframes
                .get("scale_fine_hundredths")
                .unwrap()
                .value_at(TimeCode::ZERO)
                .unwrap();
            let last = document.tracks[0].clips[0].effects[0]
                .keyframes
                .get("scale_fine_hundredths")
                .unwrap()
                .value_at(TimeCode(149))
                .unwrap();
            assert_eq!(first, baked, "{preset:?} starts from the bake");
            if preset == kinewright_agent::MotionPreset::PullOut {
                assert!(last <= baked, "{preset:?} widens from the bake");
            } else {
                assert!(last >= baked, "{preset:?} moves away from the bake");
            }
        }
    }

    /// MO1 R25: with no video track there is nothing to freeze onto.
    #[test]
    fn still_placement_refuses_without_video_track() {
        let fps = Rational::new(30, 1).unwrap();
        let asset = still_asset(4, (100, 100));
        let mut document = still_document(fps, (100, 100));
        document.tracks.clear();
        assert!(still_placement_operations(&document, &asset).is_err());
    }
}
