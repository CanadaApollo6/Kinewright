use std::{collections::BTreeMap, sync::Arc};

use eframe::egui;
use kinewright_core::{
    Analysis, AssetId, ClipId, Effect, EffectId, IncidentId, IncidentOutcome, IncidentState,
    IncidentSubject, LabelIncident, MediaAsset, MediaKind, Operation, ParamValue, RecoveryKind,
    TimeCode, Track, TrackId, TrackKind,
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
    media_workflow::{SourceDisplayState, paint_source_status, source_display_state},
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

    pub(crate) fn media_bin(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Media");
            ui.add_space(space::SIX);
            let button = egui::Button::image_and_text(Icon::Import.image(size::ICON_MD), "Import")
                .image_tint_follows_text_color(true)
                .corner_radius(radius::SM);
            if ui.add(button).on_hover_text("Import media…").clicked() {
                self.choose_media();
            }
            if ui
                .small_button("Cache")
                .on_hover_text("Inspect preview and derived-media caches")
                .clicked()
            {
                self.open_media_cache_dialog(ui.ctx());
            }
            if ui
                .small_button("Refresh")
                .on_hover_text("Recheck media files and source fingerprints")
                .clicked()
            {
                self.refresh_media_statuses_for_focused_project();
            }
        });
        ui.separator();
        let document = Arc::clone(&self.focused().document);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(space::ONE, space::HALF);
                ui.spacing_mut().button_padding.x = space::ONE_HALF;
                ui.horizontal_wrapped(|ui| {
                    self.particle_menu(ui);
                    self.blender_setup_button(ui);
                });
                self.color_settings(ui, None);
                self.shot_list(ui);
                let catalog = &document.catalog;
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
                if document.media_pool.is_empty()
                    && document.model_assets.is_empty()
                    && document.blender_scenes.is_empty()
                {
                    ui.vertical_centered(|ui| {
                        ui.add_space(space::EIGHT);
                        ui.add(Icon::Filmstrip.image(32.0).tint(color::TEXT_MUTED));
                        ui.add_space(space::TWO);
                        ui.label("No media imported");
                    });
                    return;
                }
                self.synced_cameras_list(ui);
                self.model_cards(ui);
                self.blender_cards(ui);
                let source = self.focused().selected_asset;
                let cue = (self.focused().id, source);
                let last_cue = ui.make_persistent_id("media-cue");
                let recued = ui.data(|data| data.get_temp(last_cue)) != Some(cue);
                ui.data_mut(|data| data.insert_temp(last_cue, cue));
                let media = self.focused().analysis();
                for asset in &document.media_pool {
                    let cued = source == Some(asset.id);
                    self.media_card(ui, media.as_ref(), asset, cued, cued && recued);
                    ui.add_space(space::ONE);
                }
            });
    }

    fn media_card(
        &mut self,
        ui: &mut egui::Ui,
        media: &dyn Analysis,
        asset: &MediaAsset,
        cued: bool,
        reveal: bool,
    ) {
        let status = self.media_status_for_asset(asset);
        let state = source_display_state(status.as_ref());
        let selected = cued || self.multicam.picked(asset.id);
        let id = ui.make_persistent_id(("media-card", self.focused().id, asset.id.0));
        let card = egui::UiBuilder::new().id(id).sense(egui::Sense::click());
        let response = ui
            .scope_builder(card, |ui| {
                theme::card_frame(selected).show(ui, |ui| {
                    self.media_thumbnail(ui, media, asset, state);
                    let caption_top = ui.next_widget_position().y;
                    self.media_caption(ui, asset);
                    ui.horizontal_wrapped(|ui| {
                        ui.set_row_height(ui.text_style_height(&egui::TextStyle::Body));
                        paint_source_status(ui, state);
                        ui.colored_label(
                            color::TEXT_SECONDARY,
                            egui::RichText::new(asset_metadata(asset)).size(type_size::CAPTION),
                        );
                    });
                    if state.blocks_preview() {
                        ui.colored_label(color::STATUS_DANGER, state.description());
                    } else if cued && state == SourceDisplayState::OnlineUnverified {
                        ui.colored_label(color::STATUS_WARNING, state.description());
                    }
                    if cued {
                        self.source_actions(ui, asset);
                        self.source_summary(ui);
                        if reveal {
                            let mut target = ui.min_rect();
                            if target.height() > ui.clip_rect().height() {
                                target.min.y = caption_top;
                            }
                            ui.scroll_to_rect(target, None);
                        }
                    }
                    if let Some(display) = source_color_display(
                        asset,
                        &self.focused().document.color_context.management,
                    ) {
                        if display.warning || display.blocking {
                            source_color_label(ui, display);
                            if cued {
                                self.assume_sdr_button(ui, asset);
                            }
                        } else if cued {
                            ui.collapsing("Source details", |ui| {
                                source_color_label(ui, display);
                                self.assume_sdr_button(ui, asset);
                            });
                        }
                    }
                    if cued {
                        self.show_asset_incidents(ui, asset.id);
                    }
                    if let Some(bin) = self
                        .focused()
                        .document
                        .catalog
                        .bins
                        .iter()
                        .find(|bin| bin.assets.contains(&asset.id))
                    {
                        ui.colored_label(color::TEXT_MUTED, format!("BIN · {}", bin.name));
                    }
                });
            })
            .response;
        if ui.is_rect_visible(response.rect) {
            theme::paint_raised_lighting(ui.painter(), response.rect, radius::px(radius::MD));
        }
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                ui.is_enabled(),
                selected,
                &asset.name,
            )
        });
        if response.gained_focus() {
            response.scroll_to_me(None);
        }
        if response.has_focus() {
            ui.painter().rect_stroke(
                response.rect,
                radius::MD,
                egui::Stroke::new(2.0, color::FOCUS),
                egui::StrokeKind::Inside,
            );
        }
        if response.clicked()
            && !self.pick_for_sync(asset.id, ui.input(|input| input.modifiers.ctrl))
        {
            self.focused_mut().cue_source_asset(asset.id);
        }
    }

    fn media_caption(&mut self, ui: &mut egui::Ui, asset: &MediaAsset) {
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), size::CONTROL_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let add = icons::button(ui, Icon::Add, "Add to timeline");
                crate::mixer_ui::record_keyed_rect("media_add", asset.id.0, add.rect);
                if add.gained_focus() {
                    add.scroll_to_me(None);
                }
                if add.has_focus() {
                    ui.painter().rect_stroke(
                        add.rect,
                        radius::SM,
                        egui::Stroke::new(2.0, color::FOCUS),
                        egui::StrokeKind::Inside,
                    );
                }
                if add.clicked() {
                    self.add_asset_to_timeline(asset.id);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let name =
                        egui::RichText::new(&asset.name).font(theme::semibold(type_size::BODY));
                    ui.add(egui::Label::new(name).selectable(false).truncate());
                });
            },
        );
    }

    fn media_thumbnail(
        &mut self,
        ui: &mut egui::Ui,
        media: &dyn Analysis,
        asset: &MediaAsset,
        state: SourceDisplayState,
    ) {
        if asset.kind == MediaKind::Image {
            return;
        }
        let width = ui.available_width().max(120.0);
        let height = (width * 9.0 / 16.0).clamp(72.0, 126.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let painter = ui.painter();
        painter.rect_filled(rect, radius::SM, color::MEDIA_SHADOW);
        if state.blocks_preview() {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                state.label(),
                theme::semibold(type_size::CAPTION),
                color::STATUS_DANGER,
            );
        } else if asset.kind == MediaKind::Audio {
            Icon::Waveform.image(28.0).tint(color::TEXT_MUTED).paint_at(
                ui,
                egui::Rect::from_center_size(rect.center(), egui::vec2(28.0, 28.0)),
            );
        } else if let Some(texture) = self
            .visual_cache
            .thumbnail(media, asset, TimeCode::ZERO, 256)
        {
            painter.image(
                texture.id(),
                crate::studio::fit(rect, texture.size_vec2()),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                color::MEDIA_TINT_78,
            );
        }
        let duration_size = egui::vec2(76.0, 18.0);
        let badge = egui::Rect::from_min_size(
            rect.right_bottom() - duration_size - egui::vec2(space::ONE, space::ONE),
            duration_size,
        );
        painter.rect_filled(badge, radius::XS, color::MEDIA_SCRIM_78);
        painter.text(
            badge.center(),
            egui::Align2::CENTER_CENTER,
            format_timecode(asset.duration, asset.fps),
            egui::FontId::new(type_size::CAPTION, egui::FontFamily::Monospace),
            color::TEXT_PRIMARY,
        );
    }

    fn source_actions(&mut self, ui: &mut egui::Ui, asset: &MediaAsset) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Relink…")
                .on_hover_text("Choose a replacement and verify its source fingerprint")
                .clicked()
            {
                self.choose_relink_for_asset(asset.id);
            }
            if asset.kind.supports(TrackKind::Video) {
                self.color_settings(ui, Some(asset));
            } else if crate::sound_cue_ui::sound_cue_button(ui, asset) {
                self.open_sound_cue_dialog(asset.id);
            }
        });
    }

    fn source_summary(&self, ui: &mut egui::Ui) {
        let session = self.focused();
        let route = |lane: &str, target: Option<TrackId>| {
            target.map_or_else(
                || format!("{lane} off"),
                |track| format!("{lane} → {track}"),
            )
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = space::TWO;
            ui.set_row_height(ui.text_style_height(&egui::TextStyle::Small));
            for value in [
                format!("Frame {}", session.source_position),
                format!("In {}", session.source_in),
                format!("Out {}", session.source_out),
                route("V", session.source_video_target),
                route("A", session.source_audio_target),
            ] {
                let value = egui::RichText::new(value).size(type_size::CAPTION);
                ui.colored_label(color::TEXT_SECONDARY, value);
            }
        });
    }

    fn assume_sdr_button(&mut self, ui: &mut egui::Ui, asset: &MediaAsset) {
        if ui
            .button("Assume SDR Rec.709 metadata")
            .on_hover_text(ASSUME_SDR_REC709_TOOLTIP)
            .clicked()
        {
            self.send_operation(assume_sdr_rec709_operation(asset));
        }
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
    match (asset.kind, asset.fps.denominator()) {
        (MediaKind::Image, _) => format!("{kind}{resolution}"),
        (_, 1) => format!("{kind}{resolution} · {} fps", asset.fps.numerator()),
        (_, denominator) => format!(
            "{kind}{resolution} · {}/{denominator} fps",
            asset.fps.numerator()
        ),
    }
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

    use kinewright_core::{Command, Document, MediaAsset, Rational, TrackId};

    use super::*;
    use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};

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

    struct Panel {
        app: KinewrightApp,
        ctx: egui::Context,
        time: f64,
        height: f32,
        modifiers: egui::Modifiers,
        rects: Vec<(String, egui::Rect)>,
        _engine: Arc<kinewright_media::FfmpegMediaEngine>,
    }

    impl Panel {
        fn on(document: Document) -> Self {
            let (mut app, engine) = in1_harness(document);
            in1_silence_media_events(&mut app);
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            egui_extras::install_image_loaders(&ctx);
            ctx.enable_accesskit();
            Self {
                app,
                ctx,
                time: 0.0,
                height: 1400.0,
                modifiers: egui::Modifiers::NONE,
                rects: Vec::new(),
                _engine: engine,
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.time += 0.05;
            let _ = crate::mixer_ui::take_strip_rects();
            let size = egui::vec2(295.0, self.height);
            let app = &mut self.app;
            let output = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    time: Some(self.time),
                    modifiers: self.modifiers,
                    events,
                    ..Default::default()
                },
                |ui| app.media_bin(ui),
            );
            self.rects = crate::mixer_ui::take_strip_rects();
            output
        }

        fn settle(&mut self) -> egui::FullOutput {
            for _ in 0..3 {
                self.frame(Vec::new());
            }
            self.frame(Vec::new())
        }

        fn add(&self, asset: u64) -> egui::Rect {
            let name = format!("media_add:{asset}");
            let found = self.rects.iter().find(|(held, _)| *held == name);
            found.expect("every card lays out Add").1
        }

        fn click_name(&mut self, asset: u64, modifiers: egui::Modifiers) -> egui::FullOutput {
            self.settle();
            let add = self.add(asset);
            let pos = egui::pos2(add.left() - 100.0, add.center().y);
            self.modifiers = modifiers;
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers,
            };
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            self.modifiers = egui::Modifiers::NONE;
            self.frame(vec![egui::Event::PointerGone]);
            self.settle()
        }
    }

    impl Drop for Panel {
        fn drop(&mut self) {
            in1_shutdown(&mut self.app);
        }
    }

    fn shapes(output: &egui::FullOutput) -> Vec<(egui::Rect, &egui::Shape)> {
        fn flatten<'a>(
            clip: egui::Rect,
            shape: &'a egui::Shape,
            into: &mut Vec<(egui::Rect, &'a egui::Shape)>,
        ) {
            match shape {
                egui::Shape::Vec(nested) => {
                    for shape in nested {
                        flatten(clip, shape, into);
                    }
                }
                _ => into.push((clip, shape)),
            }
        }
        let mut flat = Vec::new();
        for clipped in &output.shapes {
            flatten(clipped.clip_rect, &clipped.shape, &mut flat);
        }
        flat
    }

    fn texts_in_view(output: &egui::FullOutput) -> Vec<String> {
        shapes(output)
            .into_iter()
            .filter_map(|(clip, shape)| match shape {
                egui::Shape::Text(text) if clip.contains_rect(shape.visual_bounding_rect()) => {
                    Some(text.galley.text().to_owned())
                }
                _ => None,
            })
            .collect()
    }

    fn shows(output: &egui::FullOutput, expected: &str) -> bool {
        texts_in_view(output)
            .iter()
            .any(|text| text.contains(expected))
    }

    fn cameras() -> Document {
        let mut document = still_document(Rational::new(24, 1).unwrap(), (1280, 720));
        document.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        });
        for (id, kind) in [(1, MediaKind::Video), (2, MediaKind::AudioVideo)] {
            document.media_pool.push(MediaAsset {
                path: format!("camera{id}.mp4").into(),
                name: format!("camera{id}.mp4"),
                kind,
                duration: TimeCode(48),
                color_description: document.color_context.delivery.clone(),
                ..still_asset(id, document.resolution)
            });
        }
        document.media_pool.push(MediaAsset {
            color_description: document.color_context.delivery.clone(),
            ..still_asset(3, document.resolution)
        });
        document
    }

    #[test]
    fn resting_cards_paint_add_and_name_it_once() {
        let mut panel = Panel::on(cameras());
        panel.app.focused_mut().cue_source_asset(AssetId(2));
        let output = panel.settle();
        for asset in 1..=3 {
            let add = panel.add(asset);
            let icon = shapes(&output).into_iter().any(|(clip, shape)| {
                matches!(shape, egui::Shape::Rect(icon)
                    if icon.brush.is_some() && icon.fill.a() > 0
                        && add.contains_rect(icon.rect) && clip.contains_rect(icon.rect))
            });
            assert!(
                icon,
                "card {asset} shows its Add at {add:?} without hover or focus"
            );
        }
        let tree = output.platform_output.accesskit_update.unwrap();
        let named: Vec<_> = tree
            .nodes
            .iter()
            .filter(|(_, node)| node.label() == Some("Add to timeline"))
            .map(|(_, node)| node.role())
            .collect();
        assert_eq!(named, [egui::accesskit::Role::Button; 3]);
    }

    #[test]
    fn keyboard_focus_rings_add_and_places_that_clip() {
        let mut panel = Panel::on(cameras());
        panel.app.focused_mut().cue_source_asset(AssetId(2));
        panel.settle();
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let ringed = |output: &egui::FullOutput, add: egui::Rect| {
            shapes(output).into_iter().any(|(_, shape)| {
                matches!(shape, egui::Shape::Rect(ring)
                    if ring.rect == add && ring.stroke.color == color::FOCUS
                        && ring.stroke.width >= 2.0)
            })
        };
        assert!(!ringed(&panel.frame(Vec::new()), panel.add(1)));
        let mut focused = false;
        for _ in 0..40 {
            panel.frame(vec![key(egui::Key::Tab)]);
            let output = panel.settle();
            if ringed(&output, panel.add(1)) {
                focused = true;
                break;
            }
        }
        assert!(focused, "Tab reaches the first card's Add");
        panel.frame(vec![key(egui::Key::Enter)]);
        panel
            .app
            .focused()
            .core
            .request(Command::Query(kinewright_core::Query::Document))
            .unwrap();
        panel.app.poll_background(&panel.ctx);
        let placed = Arc::clone(&panel.app.focused().document);
        assert_eq!(placed.tracks[0].clips.len(), 1);
        assert_eq!(placed.tracks[0].clips[0].asset, AssetId(1));
    }

    #[test]
    fn cued_card_keeps_source_position_marks_and_routes() {
        let mut panel = Panel::on(cameras());
        panel.app.focused_mut().cue_source_asset(AssetId(2));
        let session = panel.app.focused_mut();
        session.source_position = TimeCode(12);
        session.source_in = TimeCode(4);
        session.source_out = TimeCode(40);
        let output = panel.settle();
        for value in ["Frame 12", "In 4", "Out 40", "V → 1", "A → 2"] {
            assert!(shows(&output, value), "cued card shows {value}");
        }
        panel.app.focused_mut().source_audio_target = None;
        assert!(shows(&panel.settle(), "A off"));

        let picked = panel.click_name(1, egui::Modifiers::CTRL);
        assert_eq!(panel.app.focused().selected_asset, Some(AssetId(2)));
        assert!(panel.app.multicam.picked(AssetId(1)));
        assert!(shows(&picked, "Frame 12"));
        assert_eq!(
            texts_in_view(&picked)
                .iter()
                .filter(|text| text.starts_with("Frame "))
                .count(),
            1,
            "a picked card gets no source values"
        );

        let cued = panel.click_name(1, egui::Modifiers::NONE);
        assert_eq!(panel.app.focused().selected_asset, Some(AssetId(1)));
        for value in ["Frame 0", "In 0", "Out 48", "V → 1", "A off"] {
            assert!(shows(&cued, value), "newly cued card shows {value}");
        }
    }

    #[test]
    fn cueing_scrolls_the_source_values_into_view() {
        let mut panel = Panel::on(cameras());
        panel.settle();
        panel.height = panel.add(1).bottom() + space::EIGHT;
        assert!(!shows(&panel.settle(), "Frame "));
        panel.click_name(1, egui::Modifiers::NONE);
        let output = panel.settle();
        for value in ["Frame 0", "In 0", "Out 48", "V → 1", "A off"] {
            assert!(shows(&output, value), "{value} is in view after the cue");
        }
        assert!(panel.add(1).top() >= 0.0, "Add stays in view");
    }

    #[test]
    fn cueing_a_card_above_the_view_reveals_its_name_actions_and_marks() {
        let mut panel = Panel::on(cameras());
        panel.height = 280.0;
        panel.settle();
        panel.app.focused_mut().cue_source_asset(AssetId(2));
        panel.settle();
        let second = panel.settle();
        assert!(
            shows(&second, "camera2.mp4"),
            "{:?}",
            texts_in_view(&second)
        );
        assert!(!shows(&second, "camera1.mp4"));

        panel.app.focused_mut().cue_source_asset(AssetId(1));
        panel.settle();
        let first = panel.settle();
        for value in [
            "Frame 0",
            "A off",
            "camera1.mp4",
            "Relink…",
            "Interpret footage",
        ] {
            assert!(
                shows(&first, value),
                "expected {value} after cueing up, got {:?}",
                texts_in_view(&first)
            );
        }
    }

    #[test]
    fn offline_and_unknown_colour_warnings_stay_on_uncued_cards() {
        let mut document = cameras();
        document.media_pool[0].path = "missing.mp4".into();
        document.media_pool[0].color_description = kinewright_core::ColorDescription::default();
        let mut panel = Panel::on(document);
        let offline = SourceDisplayState::Offline;
        let started = std::time::Instant::now();
        let mut output = panel.settle();
        while !shows(&output, offline.description()) && started.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            panel.app.poll_background(&panel.ctx);
            output = panel.frame(Vec::new());
        }
        for warning in [offline.label(), offline.description(), "P:unknown"] {
            assert!(shows(&output, warning), "uncued card shows {warning}");
        }
        assert!(
            !shows(&output, "Relink…"),
            "actions belong to the cued card"
        );
    }

    #[test]
    fn selected_source_keeps_the_first_card_in_reach_at_laptop_height() {
        let mut document = still_document(Rational::new(24, 1).unwrap(), (1280, 720));
        document.media_pool.push(MediaAsset {
            path: "clip.mp4".into(),
            name: "clip.mp4".into(),
            kind: MediaKind::Video,
            duration: TimeCode(48),
            color_description: document.color_context.delivery.clone(),
            ..still_asset(1, document.resolution)
        });
        document.media_pool.push(MediaAsset {
            color_description: document.color_context.delivery.clone(),
            ..still_asset(2, document.resolution)
        });
        let mut bench = crate::graphic_copy_ui::tests::Bench::on(document);
        bench.screen = egui::vec2(295.0, 402.0);
        bench.app.focused_mut().cue_source_asset(AssetId(2));
        for _ in 0..3 {
            bench.frame(Vec::new(), KinewrightApp::media_bin);
        }
        let add = bench.rect("media_add:1").unwrap();
        let panel = egui::Rect::from_min_size(egui::Pos2::ZERO, bench.screen);
        assert!(panel.contains_rect(add), "Add at {add:?} outside {panel:?}");
        bench.press("media_add:1", KinewrightApp::media_bin);
        bench.settle();
        let placed = bench.document();
        assert_eq!(placed.tracks[0].clips.len(), 1);
        assert_eq!(placed.tracks[0].clips[0].asset, AssetId(1));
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
