//! Voice commands share the authenticated owner and C5's per-note publication slot.
use super::*;
use kinewright_media::voice_note::{OriginalVoiceAsr, VoiceCompletion, VoiceTask, VoiceTranscript};
use kinewright_project::{
    studio_records::{FeedbackAnchor, JobId, MetadataEnvelope, NoteId, VoiceRef},
    voice_ingress::VoiceUpload,
    voice_store::{JobKey, VoiceNoteHandle},
};

const VOICE_METADATA_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum VoiceReceipt {
    Absent,
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceStatus {
    pub voice: VoiceRef,
    pub anchor: FeedbackAnchor,
    pub complete: bool,
    pub capture_error: Option<String>,
    pub progress: String,
    pub text: String,
    /// The last attempt stopped because the speech model is not installed.
    #[serde(default)]
    pub awaiting_model: bool,
}

pub(super) type Task = VoiceTask<JobKey>;

pub(super) struct Job {
    note: VoiceNoteHandle,
    envelope: MetadataEnvelope,
    state: Inference,
}

enum Inference {
    Running(Task),
    Pending(JobKey, VoiceTranscript),
    Saving,
    AwaitingModel,
    NoSpeech,
    Failed(String),
}

impl Job {
    fn occupies_slot(&self) -> bool {
        matches!(self.state, Inference::Running(_) | Inference::Pending(..))
    }

    fn poll(&mut self, owner: &mut Ja1EditingSession) -> Result<bool, BundleError> {
        if let Inference::Running(task) = &mut self.state {
            match task.try_complete() {
                Ok(None) => (),
                Ok(Some(VoiceCompletion {
                    key,
                    result: Ok(transcript),
                })) => {
                    self.state = Inference::Pending(key, transcript);
                }
                Ok(Some(VoiceCompletion {
                    result: Err(error), ..
                }))
                | Err(error) => {
                    self.state = Inference::Failed(error.to_string());
                }
            }
        }
        owner.retry_voice(&self.note)?;
        if matches!(self.state, Inference::Saving) {
            return Ok(false);
        }
        self.submit_pending(owner)
    }

    pub(super) fn submit_pending(
        &mut self,
        owner: &mut Ja1EditingSession,
    ) -> Result<bool, BundleError> {
        let pending = std::mem::replace(&mut self.state, Inference::Saving);
        let Inference::Pending(key, transcript) = pending else {
            self.state = pending;
            return Ok(true);
        };
        let submitted = match transcript {
            VoiceTranscript::AwaitingModel => Inference::AwaitingModel,
            VoiceTranscript::NoSpeech => Inference::NoSpeech,
            VoiceTranscript::Ready(_) => Inference::Saving,
        };
        let mut completion = Some(transcript);
        let result = owner.accept_voice_asr(&self.note, &self.envelope, &key, &mut completion);
        self.state = completion.map_or(submitted, |words| Inference::Pending(key, words));
        result
    }

    #[cfg(test)]
    pub(super) fn is_running(&self) -> bool {
        matches!(self.state, Inference::Running(_))
    }
}

impl HostClient {
    /// Settle the original command before rebinding a capture to a replacement owner.
    pub fn recover_voice_upload(
        &self,
        descriptor: &mut VoiceUpload,
    ) -> Result<Option<HostReply>, HostError> {
        let reply = self.request(HostCommand::VoiceReceipt {
            upload: descriptor.clone(),
        })?;
        let conflict = reply
            .error
            .as_ref()
            .is_some_and(|error| error.code == "id_payload_conflict");
        if let Some(error) = reply.error.as_ref()
            && !conflict
        {
            return Err(error.clone().into());
        }
        match reply.voice_receipt {
            Some(VoiceReceipt::Committed) => Ok(Some(reply)),
            _ if conflict || matches!(reply.voice_receipt, Some(VoiceReceipt::Absent)) => {
                let reply = self.request(HostCommand::IssueMetadataIssuer {
                    issuer: Some(descriptor.envelope.id.issuer.clone()),
                })?;
                if let Some(error) = reply.error {
                    return Err(error.into());
                }
                let grant = reply
                    .metadata_issuer
                    .ok_or_else(|| HostRefusal::new("voice_envelope", "No voice retry envelope"))?;
                if conflict
                    || grant.envelope.owner_epoch != descriptor.envelope.owner_epoch
                    || grant.root_generation != descriptor.root_generation
                {
                    descriptor.envelope = grant.envelope;
                    descriptor.root_generation = grant.root_generation;
                }
                Ok(None)
            }
            _ => Err(HostRefusal::new(
                "unsettled",
                "Original voice receipt is not settled; capture is kept.",
            )
            .into()),
        }
    }
    /// The body is a stream of WAV then log bytes; neither belongs in a command envelope.
    pub fn acknowledge_voice(
        &self,
        upload: VoiceUpload,
        stream: impl Read + Send + 'static,
    ) -> Result<HostReply, HostError> {
        let request = HostRequest {
            editor: self.editor.clone(),
            operation: None,
            protocol: HOST_PROTOCOL,
            project: self.endpoint().project.clone(),
            roots: self.bootstrap.roots.clone(),
            command: HostCommand::AcknowledgeVoice { upload },
        };
        let metadata = serde_json::to_string(&request)?;
        request
            .command
            .check_request_capacity(metadata.len(), VOICE_METADATA_BYTES)?;
        let response = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| HostError::Protocol(e.to_string()))?
            .post(format!("http://{}/voice", self.endpoint().address))
            .header("authorization", self.bootstrap.auth.bearer())
            .header("x-kinewright-project", &self.endpoint().project)
            .header("x-kinewright-protocol", "1")
            .header("x-kinewright-voice", metadata)
            .body(reqwest::blocking::Body::new(stream))
            .send()
            .map_err(|e| HostError::Protocol(e.to_string()))?;
        if !response.status().is_success() {
            return Err(HostRefusal::new(
                "voice_ingress",
                "Voice upload was refused; the capture is still on this computer.",
            )
            .into());
        }
        let mut bytes = Vec::new();
        response
            .take((HOST_BODY_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > HOST_BODY_BYTES {
            return Err(HostRefusal::new("capacity", "voice reply bytes").into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
}

pub(super) async fn upload_request(
    State(state): State<Arc<HttpState>>,
    request: Request,
) -> Response {
    let bearer = match check_host_headers(request.headers(), &state) {
        Ok(b) => b,
        Err(s) => return s.into_response(),
    };
    let Some(metadata) = request
        .headers()
        .get("x-kinewright-voice")
        .and_then(|h| h.to_str().ok())
        .filter(|s| s.len() <= VOICE_METADATA_BYTES)
        .and_then(|s| serde_json::from_str::<HostRequest>(s).ok())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let HostCommand::AcknowledgeVoice { upload } = &metadata.command else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if upload.validate().is_err() {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let length = upload.audio.byte_length + upload.log.byte_length;
    let Ok(permit) = Arc::clone(&state.ingress).try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    // GUI retention proof performs blocking callback IO, like ordinary host
    // commands. It must not run on the async HTTP executor.
    let admission_state = Arc::clone(&state);
    let admission_bearer = bearer.clone();
    let admission_request = metadata.clone();
    let admission = tokio::task::spawn_blocking(move || -> Result<_, HostError> {
        let mut owner = admission_state
            .owner
            .lock()
            .map_err(|_| HostRefusal::new("owner_unavailable", "Voice owner unavailable"))?;
        let (_, _, roots) = owner.authorize_request(Some(&admission_bearer), &admission_request)?;
        owner.prove_retention()?;
        for pin in &owner.pins {
            if !roots.permits(&pin.anchor, true) {
                return Err(HostRefusal::roots("voice project write root").into());
            }
        }
        Ok(owner.owner()?.reserve_voice_capture()?)
    })
    .await;
    let reservation = match admission {
        Ok(Ok(reservation)) => reservation,
        Ok(Err(error)) => {
            return json_response(&HostReply {
                error: Some(error.refusal()),
                ..HostReply::default()
            });
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let bytes = match tokio::time::timeout(
        Duration::from_secs(15),
        to_bytes(request.into_body(), usize::try_from(length).unwrap_or(0)),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    if bytes.len() as u64 != length {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let Ok(mut owner) = state.owner.lock() else {
            return HostReply {
                error: Some(HostRefusal::new(
                    "owner_unavailable",
                    "Voice owner unavailable",
                )),
                ..HostReply::default()
            };
        };
        owner.voice_payload = Some((bytes.to_vec(), reservation));
        let reply = owner.execute_bearer(Some(&bearer), metadata);
        owner.voice_payload = None;
        reply
    })
    .await;
    match result {
        Ok(reply) => json_response(&reply),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

impl HostCommandOwner {
    pub(super) fn voice_command(
        &mut self,
        command: HostCommand,
        reply: &mut HostReply,
    ) -> Result<(), HostError> {
        match command {
            HostCommand::VoiceReceipt { upload } => {
                use kinewright_project::receipts::ReceiptLookup;
                let lookup = self.owner()?.voice_receipt(&upload)?;
                let known = match &lookup {
                    ReceiptLookup::Committed(_) | ReceiptLookup::Retired(_) => true,
                    ReceiptLookup::Absent | ReceiptLookup::IdPayloadConflict => {
                        if self.owner()?.has_unresolved_publication() {
                            return Err(BundleError::Unsettled.into());
                        }
                        // The digest includes generation and the log. A changed
                        // kept descriptor can conflict with its own saved note.
                        self.owner()?
                            .feedback_index()?
                            .notes
                            .contains_key(&upload.note)
                    }
                    _ => return Err(BundleError::Unsettled.into()),
                };
                reply.voice_receipt = Some(if known {
                    let status = self.voice_status(&upload.note)?;
                    if status.voice.audio_ref != upload.audio
                        || status.voice.playhead_log_ref.as_ref() != Some(&upload.log)
                        || status.voice.duration_micros != upload.duration_micros
                    {
                        return Err(BundleError::HistoryChanged.into());
                    }
                    reply.voice = Some(status);
                    VoiceReceipt::Committed
                } else if matches!(lookup, ReceiptLookup::IdPayloadConflict) {
                    return Err(HostRefusal::new(
                        "id_payload_conflict",
                        "Original voice command payload changed",
                    )
                    .into());
                } else {
                    VoiceReceipt::Absent
                });
            }
            HostCommand::AcknowledgeVoice { upload } => {
                let (bytes, reservation) = self.voice_payload.take().ok_or_else(|| {
                    HostRefusal::new("stream_required", "Use the bounded voice upload endpoint")
                })?;
                let voice = self
                    .owner_mut()?
                    .acknowledge_voice(&upload, &*bytes, reservation)?;
                // The publisher's receipt is the acknowledgment boundary; creating a job view
                // must not turn an already committed capture into a failed acknowledgment.
                let log: kinewright_media::voice_note::PlayheadLog<FeedbackAnchor> =
                    serde_json::from_slice(
                        &bytes[usize::try_from(upload.audio.byte_length)
                            .map_err(|_| BundleError::Capacity("voice length"))?..],
                    )?;
                reply.voice = Some(
                    if voice.original_asr_ref.is_some()
                        || voice.chosen_transcript_revision.is_some()
                    {
                        self.voice_status(&voice.note_id)?
                    } else {
                        VoiceStatus {
                            voice,
                            anchor: log.samples[0].displayed.clone(),
                            complete: log.capture_status.as_ref().is_some_and(|s| s.complete),
                            capture_error: log.capture_status.and_then(|s| s.capture_error),
                            progress: "Audio saved".into(),
                            text: String::new(),
                            awaiting_model: false,
                        }
                    },
                );
            }
            HostCommand::StartTranscription { note } => {
                self.poll_voice(&note)?;
                let handle = self.owner()?.voice_note(&note)?;
                let (snapshot, attempted) = handle.snapshot_with_attempt()?;
                if !attempted
                    && let Some(job) = self.voice_jobs.remove(&note)
                    && let Inference::Running(task) = job.state
                {
                    self.retiring_voice_tasks.push(task);
                }
                let voice = snapshot.voice;
                if voice.original_asr_ref.is_none()
                    && !self.voice_jobs.get(&note).is_some_and(Job::occupies_slot)
                {
                    self.require_voice_slot()?;
                    let data_dir = self
                        .config
                        .data_dir
                        .as_ref()
                        .map_or_else(kinewright_media::default_data_dir, |root| Ok(root.clone()))
                        .map_err(|error| HostError::Protocol(error.to_string()))?;
                    let issuer = self.owner_mut()?.issue_metadata_issuer()?;
                    let envelope = self.owner()?.metadata_envelope(
                        kinewright_project::receipts::CommandId {
                            issuer,
                            sequence: 1,
                        },
                    )?;
                    let task = self
                        .owner()?
                        .start_voice_transcription(&handle, &voice, 0, data_dir)?;
                    self.voice_jobs.insert(
                        note.clone(),
                        Job {
                            note: handle,
                            envelope,
                            state: Inference::Running(task),
                        },
                    );
                }
                reply.voice = Some(self.voice_status(&note)?);
            }
            HostCommand::VoiceStatus { note } => {
                self.poll_voice(&note)?;
                reply.voice = Some(self.voice_status(&note)?);
            }
            HostCommand::ChooseTranscript {
                envelope,
                note,
                text_ref,
            } => {
                self.owner_mut()?
                    .choose_voice_transcript(&envelope, &note, text_ref)?;
                reply.voice = Some(self.voice_status(&note)?);
            }
            HostCommand::ReadVoiceRange {
                revision,
                start_micros,
                end_micros,
            } => {
                let feedback = self.owner()?.read_feedback(&revision)?;
                let voice = feedback.revision.voice_ref.as_ref().ok_or_else(|| {
                    HostRefusal::new("voice_missing", "This revision has no voice note")
                })?;
                let allowed =
                    voice
                        .range
                        .clone()
                        .unwrap_or(kinewright_project::studio_records::AudioRange {
                            start_micros: 0,
                            end_micros: voice.duration_micros,
                        });
                if start_micros < allowed.start_micros
                    || end_micros > allowed.end_micros
                    || start_micros >= end_micros
                {
                    return Err(HostRefusal::new(
                        "private_range",
                        "The requested audio is outside this revision's selected range",
                    )
                    .into());
                }
                let audio = self.owner()?.store()?.read_evidence(&voice.audio_ref)?;
                reply.voice_audio = Some(
                    kinewright_media::voice_note::voice_range_wav(&audio, start_micros, end_micros)
                        .map_err(|e| HostError::Protocol(e.to_string()))?,
                );
            }
            _ => return Err(HostRefusal::new("voice_command", "Unsupported voice command").into()),
        }
        Ok(())
    }
    fn require_voice_slot(&mut self) -> Result<(), HostError> {
        // The editor polls only the open note. Collect completions left by
        // switching notes before refusing a third request.
        let busy: Vec<_> = self
            .voice_jobs
            .iter()
            .filter(|(_, job)| job.occupies_slot())
            .map(|(note, _)| note.clone())
            .collect();
        if busy.len() + self.retiring_voice_tasks.len() < 2 {
            return Ok(());
        }
        for note in busy {
            self.poll_voice(&note)?;
            if !self.voice_jobs.get(&note).is_some_and(Job::occupies_slot) {
                return Ok(());
            }
        }
        Err(BundleError::Capacity("voice inference and pending slot").into())
    }
    fn poll_voice(&mut self, note: &NoteId) -> Result<(), HostError> {
        self.retiring_voice_tasks
            .retain_mut(|task| matches!(task.try_complete(), Ok(None)));
        let Some(mut job) = self.voice_jobs.remove(note) else {
            return Ok(());
        };
        let result = self.owner_mut().and_then(|owner| match job.poll(owner) {
            Ok(current) => Ok(current),
            Err(BundleError::Unsettled) => Ok(true),
            Err(error) => Err(error.into()),
        });
        if !matches!(result, Ok(false)) {
            self.voice_jobs.insert(note.clone(), job);
        }
        result.map(|_| ())
    }
    fn voice_status(&self, note: &NoteId) -> Result<VoiceStatus, HostError> {
        let (snapshot, attempted) = self.owner()?.voice_note(note)?.snapshot_with_attempt()?;
        let voice = &snapshot.voice;
        let mut text = String::new();
        if let Some(reference) = &voice.chosen_transcript_revision {
            text = String::from_utf8(self.owner()?.store()?.read_evidence(reference)?.to_vec())
                .map_err(|e| HostError::Protocol(e.to_string()))?;
        } else if let Some(reference) = &voice.original_asr_ref {
            let asr: OriginalVoiceAsr<
                kinewright_project::bundle_records::ProjectId,
                NoteId,
                JobId,
                FeedbackAnchor,
            > = serde_json::from_slice(&self.owner()?.store()?.read_evidence(reference)?)?;
            if let VoiceTranscript::Ready(words) = asr.transcript {
                text = words
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
            }
        }
        let (progress, awaiting_model) = if voice.original_asr_ref.is_some()
            || (voice.chosen_transcript_revision.is_some() && !attempted)
        {
            ("Transcript ready".into(), false)
        } else {
            match self.voice_jobs.get(note).map(|job| &job.state) {
                None => ("Audio saved".into(), false),
                Some(Inference::Running(_)) => ("Transcribing…".into(), false),
                Some(
                    Inference::AwaitingModel
                    | Inference::Pending(_, VoiceTranscript::AwaitingModel),
                ) => (
                    format!(
                        "{} is not installed. Audio is saved; download the model to transcribe.",
                        kinewright_media::recognizer::default_model().name
                    ),
                    true,
                ),
                Some(Inference::NoSpeech | Inference::Pending(_, VoiceTranscript::NoSpeech)) => {
                    ("No speech detected. Audio is saved.".into(), false)
                }
                Some(Inference::Pending(_, VoiceTranscript::Ready(_)) | Inference::Saving) => {
                    ("Saving transcript…".into(), false)
                }
                Some(Inference::Failed(error)) => (error.clone(), false),
            }
        };
        Ok(VoiceStatus {
            progress,
            text,
            awaiting_model,
            voice: snapshot.voice,
            anchor: snapshot.anchor,
            complete: snapshot.complete,
            capture_error: snapshot.capture_error,
        })
    }
}
