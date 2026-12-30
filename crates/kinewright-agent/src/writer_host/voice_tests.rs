#[cfg(test)]
mod tests {
    //! C8 witnesses use the same transport and recovery client as Studio.
    use crate::writer_host::ja_s3_host::{accepted, feedback_revision, metadata, publish_command};
    use crate::writer_host::*;
    use kinewright_media::{
        test_support::TempDirectory,
        voice_note::{CaptureStatus, PlayheadLog},
    };
    use kinewright_project::{
        receipts::ReceiptResult, studio_records::*, voice_ingress::VoiceUpload,
    };
    use std::{io::Cursor, path::Path, sync::mpsc, time::Instant};

    fn fixture() -> (TempDirectory, WriterHost, Vec<ObjectRef>) {
        let temp = TempDirectory::new_in(
            &kinewright_media::test_support::workspace_target_dir(),
            "c8-voice",
        );
        let [fixture, _] =
            kinewright_project::c0_fixtures::build_c0_fixture_pair(temp.root()).unwrap();
        let pool = kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        );
        let mut bundle = kinewright_project::bundle::LoadedBundle::read(&fixture.path, &pool)
            .unwrap()
            .into_writer()
            .unwrap();
        let mut refs = Vec::new();
        for bytes in [b"original feedback".as_slice(), b"[]", b"{}"] {
            let reference = ref_for(bytes);
            let sealed = bundle
                .store_mut()
                .unwrap()
                .admit_blob(&mut &*bytes, &reference, &[])
                .unwrap();
            bundle.retain_evidence(&reference).unwrap();
            refs.push(reference);
            drop(sealed);
        }
        let mut loaded =
            kinewright_project::bundle::LoadedBundle::read(&fixture.path, &pool).unwrap();
        let core = loaded.open_manual().unwrap();
        let inputs = loaded
            .manual_checkpoint()
            .unwrap()
            .input_manifest_ref
            .clone();
        bundle.save(&core, &inputs).unwrap();
        drop(bundle);
        let host = WriterHost::start(HostConfig {
            data_dir: Some((temp.path("scheduler")).with_extension("voice-data")),
            desktop_notifications: false,
            scheduler_settings: Some(temp.path("scheduler")),
            project: "s3-capabilities".into(),
            path: Some(fixture.path),
            roots: SessionRoots {
                read: vec![temp.root().into()],
                write: vec![temp.root().into()],
            },
            origin: HostOrigin::Headless,
        })
        .unwrap();
        (temp, host, refs)
    }

    fn wav(silence: bool) -> Vec<u8> {
        let mut out = b"RIFF".to_vec();
        out.extend(32_036_u32.to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16_u32.to_le_bytes());
        out.extend(1_u16.to_le_bytes());
        out.extend(1_u16.to_le_bytes());
        out.extend(16_000_u32.to_le_bytes());
        out.extend(32_000_u32.to_le_bytes());
        out.extend(2_u16.to_le_bytes());
        out.extend(16_u16.to_le_bytes());
        out.extend(b"data");
        out.extend(32_000_u32.to_le_bytes());
        for n in 0..16_000 {
            let sample: i16 = if silence {
                0
            } else if n < 8000 {
                3000
            } else {
                -7000
            };
            out.extend(sample.to_le_bytes());
        }
        out
    }
    fn ref_for(bytes: &[u8]) -> ObjectRef {
        ObjectRef {
            sha256: kinewright_media::sha256_bytes(bytes),
            byte_length: bytes.len() as u64,
            record_kind: kinewright_project::bundle_records::RecordKind::OwnedEvidence,
        }
    }
    fn snapshot(host: &WriterHost) -> SnapshotKey {
        let producer = host
            .attach(
                "voice-snapshot".into(),
                AttachmentRole::Producer,
                host.roots.clone(),
            )
            .unwrap();
        let reply = accepted(producer.request(publish_command(host, &producer)).unwrap());
        let ReceiptResult::Metadata {
            result: MetadataResult::Snapshot(key),
        } = reply.metadata.unwrap().result
        else {
            panic!("snapshot")
        };
        key
    }
    fn descriptor(
        client: &HostClient,
        key: SnapshotKey,
        refs: &[ObjectRef],
        silence: bool,
    ) -> (VoiceUpload, Vec<u8>, Vec<u8>) {
        let mut anchor = feedback_revision(key, refs).anchor;
        anchor.fps.numerator = 30;
        let mut log = PlayheadLog::new(anchor);
        log.version = 2;
        log.capture_status = Some(CaptureStatus {
            complete: true,
            capture_error: None,
        });
        let log = serde_json::to_vec(&log).unwrap();
        let wav = wav(silence);
        let grant = accepted(
            client
                .request(HostCommand::IssueMetadataIssuer { issuer: None })
                .unwrap(),
        )
        .metadata_issuer
        .unwrap();
        let descriptor = VoiceUpload {
            envelope: grant.envelope,
            root_generation: grant.root_generation,
            note: NoteId::fresh().unwrap(),
            duration_micros: 1_000_000,
            audio: ref_for(&wav),
            log: ref_for(&log),
        };
        (descriptor, wav, log)
    }
    fn send(client: &HostClient, upload: &VoiceUpload, wav: &[u8], log: &[u8]) -> HostReply {
        accepted(
            client
                .acknowledge_voice(upload.clone(), Cursor::new([wav, log].concat()))
                .unwrap(),
        )
    }
    fn usage(host: &WriterHost) -> kinewright_project::storage_budget::StorageUsage {
        host.owner
            .upgrade()
            .unwrap()
            .lock()
            .unwrap()
            .owner()
            .unwrap()
            .store()
            .unwrap()
            .usage()
            .unwrap()
    }
    fn notes(client: &HostClient) -> FeedbackIndex {
        accepted(client.request(HostCommand::ListFeedback).unwrap())
            .feedback_index
            .unwrap()
    }

    #[test]
    fn fix1_stalled_voice_body_releases_permit_and_reservation() {
        use std::io::{Read as _, Write as _};
        let (_temp, host, refs) = fixture();
        let client = host.client();
        let (upload, wav, log) = descriptor(&client, snapshot(&host), &refs, false);
        let before = usage(&host);
        let request = HostRequest {
            editor: client.editor.clone(),
            operation: None,
            protocol: HOST_PROTOCOL,
            project: client.endpoint().project.clone(),
            roots: client.bootstrap.roots.clone(),
            command: HostCommand::AcknowledgeVoice {
                upload: upload.clone(),
            },
        };
        let mut socket = std::net::TcpStream::connect(client.endpoint().address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(25)))
            .unwrap();
        write!(socket, "POST /voice HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: {}\r\nx-kinewright-project: {}\r\nx-kinewright-protocol: 1\r\nx-kinewright-voice: {}\r\nContent-Length: {}\r\n\r\nx", client.bootstrap.auth.bearer(), client.endpoint().project, serde_json::to_string(&request).unwrap(), wav.len()+log.len()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while usage(&host).reserved_bytes == before.reserved_bytes {
            assert!(Instant::now() < deadline, "FIX1_UPLOAD_ADMITTED");
            thread::sleep(Duration::from_millis(10));
        }
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with("HTTP/1.1 408"),
            "FIX1_BODY_DEADLINE {response}"
        );
        assert_eq!(usage(&host).reserved_bytes, before.reserved_bytes);
        assert_eq!(usage(&host).objects, before.objects);
        send(&client, &upload, &wav, &log);
        assert_eq!(notes(&client).notes.len(), 1);
    }

    #[test]
    fn c8_bounds_refuse_without_objects_or_reservations() {
        let (_temp, host, refs) = fixture();
        let key = snapshot(&host);
        let client = host.client();
        let (mut upload, wav, log) = descriptor(&client, key, &refs, false);
        let before = usage(&host);
        // Valid one-second PCM with an excessive ancillary WAV chunk tests the physical bound.
        let length = 3_905_538_usize;
        let junk = length - wav.len() - 8;
        let mut oversized = wav[..12].to_vec();
        oversized.extend(b"JUNK");
        oversized.extend(u32::try_from(junk).unwrap().to_le_bytes());
        oversized.resize(20 + junk, 0);
        oversized.extend(&wav[12..]);
        oversized[4..8].copy_from_slice(&u32::try_from(length - 8).unwrap().to_le_bytes());
        upload.audio = ref_for(&oversized);
        let result = client.acknowledge_voice(
            upload.clone(),
            Cursor::new([&oversized[..], &log[..]].concat()),
        );
        assert!(
            result.is_err() || result.unwrap().error.is_some(),
            "C8_OVERSIZE_REFUSED"
        );
        let after = usage(&host);
        assert_eq!(after.objects, before.objects, "C8_OVERSIZE_NO_OBJECT");
        assert_eq!(
            after.reserved_bytes, before.reserved_bytes,
            "C8_OVERSIZE_NO_RESERVATION"
        );
        upload.audio = ref_for(&wav);
        assert!(
            client
                .acknowledge_voice(upload.clone(), Cursor::new(wav[..100].to_vec()))
                .is_err(),
            "C8_TRUNCATED_REFUSED"
        );
        let after = usage(&host);
        assert_eq!(after.objects, before.objects);
        assert_eq!(after.reserved_bytes, before.reserved_bytes);
        assert!(notes(&client).notes.is_empty());
        send(&client, &upload, &wav, &log);
        assert_eq!(notes(&client).notes.len(), 1);
    }

    fn transcript_choice(
        client: &HostClient,
        upload: &VoiceUpload,
        text: &[u8],
    ) -> (ObjectRef, MetadataIssuer) {
        let text_ref = accepted(
            client
                .request(HostCommand::AdmitFeedbackEvidence {
                    kind: FeedbackEvidenceKind::Text,
                    bytes: text.to_vec(),
                })
                .unwrap(),
        )
        .feedback_evidence
        .unwrap();
        let grant = accepted(
            client
                .request(HostCommand::IssueMetadataIssuer {
                    issuer: Some(upload.envelope.id.issuer.clone()),
                })
                .unwrap(),
        )
        .metadata_issuer
        .unwrap();
        (text_ref, grant)
    }

    #[test]
    fn c8_private_range_and_transcript_in_batch() {
        let (_temp, host, refs) = fixture();
        let key = snapshot(&host);
        let client = host.client();
        let (upload, wav, log) = descriptor(&client, key.clone(), &refs, false);
        let mut voice = send(&client, &upload, &wav, &log).voice.unwrap().voice;
        let text = b"Make this chart warmer, please.";
        let (text_ref, grant) = transcript_choice(&client, &upload, text);
        let mut stale = grant.envelope.clone();
        stale.owner_epoch = stale.owner_epoch.wrapping_add(1).max(1);
        let refused = client
            .request(HostCommand::ChooseTranscript {
                envelope: stale,
                note: upload.note.clone(),
                text_ref: text_ref.clone(),
            })
            .unwrap();
        assert_eq!(
            refused.error.unwrap().code,
            "history_changed",
            "C9_STALE_CHOICE_REFUSED"
        );
        let choice_generation = grant.root_generation;
        let choice = HostCommand::ChooseTranscript {
            envelope: grant.envelope,
            note: upload.note.clone(),
            text_ref: text_ref.clone(),
        };
        let status = accepted(client.request(choice.clone()).unwrap())
            .voice
            .unwrap();
        assert_eq!(status.text.as_bytes(), text, "C8_EDIT_THEN_CHOOSE");
        {
            let owner = host.owner.upgrade().unwrap();
            let owner = owner.lock().unwrap();
            assert_eq!(
                owner.owner().unwrap().metadata_generation().unwrap(),
                choice_generation + 1,
                "C9_ONE_CHOICE_PUBLICATION"
            );
            let index = owner
                .resolve_attachment(Some(&client.bootstrap.auth.bearer()))
                .unwrap();
            assert!(
                !owner.attachments[index]
                    .read_pins
                    .iter()
                    .any(|pin| pin.roots == vec![text_ref.clone()]),
                "C9_CHOSEN_TEXT_ADMISSION_RELEASED"
            );
        }
        accepted(client.request(choice).unwrap());
        voice.chosen_transcript_revision = Some(text_ref.clone());
        voice.range = Some(AudioRange {
            start_micros: 250_000,
            end_micros: 750_000,
        });
        let mut revision = feedback_revision(key, &refs);
        revision.anchor.fps.numerator = 30;
        revision.voice_ref = Some(voice);
        revision.transcript_revision = Some(text_ref);
        let saved = accepted(
            client
                .request(metadata(
                    &host,
                    &client,
                    MetadataChange::SaveFeedback(revision),
                ))
                .unwrap(),
        );
        let ReceiptResult::Metadata {
            result: MetadataResult::Feedback(reference),
        } = saved.metadata.unwrap().result
        else {
            panic!("feedback")
        };
        let allowed = accepted(
            client
                .request(HostCommand::ReadVoiceRange {
                    revision: reference.clone(),
                    start_micros: 250_000,
                    end_micros: 750_000,
                })
                .unwrap(),
        )
        .voice_audio
        .unwrap();
        assert_eq!(
            kinewright_media::voice_note::voice_audio_duration(&allowed).unwrap(),
            500_000
        );
        assert_eq!(
            allowed,
            kinewright_media::voice_note::voice_range_wav(&wav, 250_000, 750_000).unwrap()
        );
        let refused = client
            .request(HostCommand::ReadVoiceRange {
                revision: reference.clone(),
                start_micros: 0,
                end_micros: 1_000_000,
            })
            .unwrap();
        assert!(refused.error.is_some(), "C8_PRIVATE_RANGE_REFUSED");
        assert!(refused.voice_audio.is_none(), "C8_PRIVATE_NO_BYTES");
        let batch = FeedbackBatch {
            batch_id: FeedbackBatchId::fresh().unwrap(),
            revision_refs: vec![reference],
        };
        let HostCommand::Metadata {
            envelope,
            mut update,
        } = metadata(&host, &client, MetadataChange::SaveVoice(status.voice))
        else {
            unreachable!()
        };
        update.change = MetadataChange::SubmitBatch {
            batch: batch.clone(),
            request: ReviseRequest {
                command_id: envelope.id.clone(),
                batch_id: batch.batch_id.clone(),
                expected_candidate_head: upload.envelope.expected_head.unwrap(),
            },
        };
        accepted(
            client
                .request(HostCommand::Metadata { envelope, update })
                .unwrap(),
        );
        let read = accepted(
            client
                .request(HostCommand::ReadSubmittedBatch {
                    batch: batch.batch_id,
                })
                .unwrap(),
        );
        assert_eq!(
            read.submitted_revisions[0]
                .voice_ref
                .as_ref()
                .unwrap()
                .note_id,
            upload.note,
            "C8_BATCH_VOICE_REVISION"
        );
    }

    fn cache_transcript(data: &Path, upload: &VoiceUpload, text: &str) {
        kinewright_media::test_store_voice_transcript(
            data,
            &upload.audio.sha256,
            upload.duration_micros,
            &[kinewright_core::dialogue::Word {
                text: text.into(),
                start_micros: 0,
                end_micros: 900_000,
            }],
        )
        .unwrap();
    }

    fn inference_slot() -> std::sync::MutexGuard<'static, ()> {
        static INFERENCE_TESTS: Mutex<()> = Mutex::new(());
        INFERENCE_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn start_transcription(client: &HostClient, note: &NoteId) {
        let started = accepted(
            client
                .request(HostCommand::StartTranscription { note: note.clone() })
                .unwrap(),
        )
        .voice
        .unwrap();
        assert_eq!(started.progress, "Transcribing…");
        assert!(!started.awaiting_model);
    }

    fn transcribe(client: &HostClient, note: &NoteId) -> VoiceStatus {
        let _inference = inference_slot();
        start_transcription(client, note);
        wait_for_transcription(client, note)
    }

    fn wait_for_transcription(client: &HostClient, note: &NoteId) -> VoiceStatus {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let status = accepted(
                client
                    .request(HostCommand::VoiceStatus { note: note.clone() })
                    .unwrap(),
            )
            .voice
            .unwrap();
            if status.progress != "Transcribing…" {
                return status;
            }
            assert!(Instant::now() < deadline, "{}", status.progress);
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn failed_inference_can_retry_the_same_saved_note() {
        let (temp, host, refs) = fixture();
        let client = host.client();
        let (upload, wav, log) = descriptor(&client, snapshot(&host), &refs, false);
        let saved = send(&client, &upload, &wav, &log).voice.unwrap().voice;

        let data = temp.path("blocked-data");
        std::fs::write(&data, b"not a directory").unwrap();
        host.owner
            .upgrade()
            .unwrap()
            .lock()
            .unwrap()
            .config
            .data_dir = Some(data.clone());
        let failed = transcribe(&client, &upload.note);
        assert!(
            failed.progress.contains("blocked-data"),
            "{}",
            failed.progress
        );
        assert!(!failed.awaiting_model);
        assert_eq!(failed.voice, saved);

        std::fs::remove_file(&data).unwrap();
        cache_transcript(&data, &upload, "retry these words");
        let retried = transcribe(&client, &upload.note);
        assert_eq!(retried.progress, "Transcript ready");
        assert!(!retried.awaiting_model);
        assert_eq!(retried.text, "retry these words");
        assert!(retried.voice.original_asr_ref.is_some());
        assert_eq!(retried.voice.audio_ref, saved.audio_ref);
        assert_eq!(retried.voice.playhead_log_ref, saved.playhead_log_ref);
        let index = notes(&client);
        assert_eq!(index.notes.len(), 1);
        assert_eq!(index.notes[&upload.note], retried.voice);
    }

    #[test]
    fn c8_missing_model_and_silence_are_plain() {
        let (temp, host, refs) = fixture();
        let key = snapshot(&host);
        let client = host.client();
        host.owner
            .upgrade()
            .unwrap()
            .lock()
            .unwrap()
            .config
            .data_dir = Some(temp.path("no-model"));
        for silence in [false, true] {
            let (upload, wav, log) = descriptor(&client, key.clone(), &refs, silence);
            send(&client, &upload, &wav, &log);
            let status = transcribe(&client, &upload.note);
            assert!(
                status.progress.contains(if silence {
                    "No speech"
                } else {
                    "not installed"
                }),
                "C8_PLAIN_REASON {}",
                status.progress
            );
            assert!(status.text.is_empty());
            assert_eq!(status.voice.audio_ref, upload.audio);
            assert_eq!(
                status.awaiting_model, !silence,
                "only a missing model offers its download"
            );
            assert!(
                !temp.path("no-model").join("models").exists(),
                "a voice note never installs the model itself"
            );
        }
    }

    struct ProcessHost {
        client: HostClient,
        child: Child,
    }
    impl ProcessHost {
        fn start(root: &Path) -> Self {
            let executable = std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("kinewright");
            let (client, child) = HostClient::launch(
                &executable,
                HostConfig {
                    data_dir: Some((root.join("scheduler")).with_extension("voice-data")),
                    desktop_notifications: false,
                    scheduler_settings: Some(root.join("scheduler")),
                    project: "s3-capabilities".into(),
                    path: Some(root.join("c0-red.kinewright")),
                    roots: SessionRoots {
                        read: vec![root.into()],
                        write: vec![root.into()],
                    },
                    origin: HostOrigin::Headless,
                },
            )
            .unwrap();
            Self { client, child }
        }
        fn crash(&mut self) {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
        }
    }
    impl Drop for ProcessHost {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    struct Interrupted {
        bytes: Cursor<Vec<u8>>,
        entered: Option<mpsc::SyncSender<()>>,
        resume: mpsc::Receiver<()>,
    }
    impl Read for Interrupted {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.bytes.position() > 0
                && let Some(entered) = self.entered.take()
            {
                entered.send(()).unwrap();
                let _ = self.resume.recv_timeout(Duration::from_secs(15));
            }
            let len = buf.len().min(128);
            self.bytes.read(&mut buf[..len])
        }
    }
    #[test]
    fn c8_restart_before_commit_and_after_lost_reply() {
        for committed in [false, true] {
            let (temp, initial, refs) = fixture();
            let key = snapshot(&initial);
            drop(initial);
            let mut host = ProcessHost::start(temp.root());
            let (mut upload, wav, log) = descriptor(&host.client, key, &refs, false);
            let capture = temp.path("app-capture.wav");
            std::fs::write(&capture, &wav).unwrap();
            let original = upload.clone();
            if committed {
                send(&host.client, &upload, &wav, &log);
                host.crash();
            } else {
                let (entered, arrived) = mpsc::sync_channel(1);
                let (resume, resumed) = mpsc::channel();
                let client = host.client.clone();
                let descriptor = upload.clone();
                let bytes = [&wav[..], &log[..]].concat();
                let worker = thread::spawn(move || {
                    client.acknowledge_voice(
                        descriptor,
                        Interrupted {
                            bytes: Cursor::new(bytes),
                            entered: Some(entered),
                            resume: resumed,
                        },
                    )
                });
                arrived.recv_timeout(Duration::from_secs(15)).unwrap();
                host.crash();
                let _ = resume.send(());
                assert!(worker.join().unwrap().is_err());
            }
            assert_eq!(std::fs::read(&capture).unwrap(), wav, "C8_CAPTURE_RETAINED");
            let restarted = ProcessHost::start(temp.root());
            let receipt = accepted(
                restarted
                    .client
                    .request(HostCommand::VoiceReceipt {
                        upload: original.clone(),
                    })
                    .unwrap(),
            );
            assert_eq!(
                receipt.voice_receipt,
                Some(if committed {
                    VoiceReceipt::Committed
                } else {
                    VoiceReceipt::Absent
                }),
                "C8_ORIGINAL_RECEIPT_FIRST"
            );
            let settled = restarted.client.recover_voice_upload(&mut upload).unwrap();
            if committed {
                assert!(settled.is_some());
                assert_eq!(
                    upload.envelope, original.envelope,
                    "C8_NO_REISSUE_AFTER_COMMIT"
                );
            } else {
                assert!(settled.is_none());
                assert_ne!(upload.envelope.owner_epoch, original.envelope.owner_epoch);
                send(&restarted.client, &upload, &wav, &log);
            }
            let index = notes(&restarted.client);
            assert_eq!(index.notes.len(), 1, "C8_ONE_NOTE_AFTER_RESTART");
            let voice = &index.notes[&upload.note];
            assert_eq!(
                std::fs::read(
                    temp.path("c0-red.kinewright-assets/studio/objects")
                        .join(&voice.audio_ref.sha256)
                )
                .unwrap(),
                wav,
                "C8_RETRY_AUDIO_BYTES"
            );
            std::fs::remove_file(capture).unwrap();
        }
    }

    #[test]
    fn c8_acknowledged_audio_survives_host_crash_before_asr() {
        let (temp, initial, refs) = fixture();
        let key = snapshot(&initial);
        drop(initial);
        let mut host = ProcessHost::start(temp.root());
        let (upload, wav, log) = descriptor(&host.client, key, &refs, false);
        send(&host.client, &upload, &wav, &log);
        eprintln!("C8_ACKNOWLEDGED_BEFORE_HOST_CRASH");
        host.crash();
        let reopened = WriterHost::start(HostConfig {
            data_dir: Some((temp.path("scheduler")).with_extension("voice-data")),
            desktop_notifications: false,
            scheduler_settings: Some(temp.path("scheduler")),
            project: "s3-capabilities".into(),
            path: Some(temp.path("c0-red.kinewright")),
            roots: SessionRoots {
                read: vec![temp.root().into()],
                write: vec![temp.root().into()],
            },
            origin: HostOrigin::Headless,
        })
        .unwrap();
        let client = reopened.client();
        {
            let owner = reopened.owner.upgrade().unwrap();
            let owner = owner.lock().unwrap();
            let voice = owner
                .owner()
                .unwrap()
                .voice_note(&upload.note)
                .unwrap()
                .snapshot()
                .unwrap()
                .voice;
            assert_eq!(
                &*owner
                    .owner()
                    .unwrap()
                    .store()
                    .unwrap()
                    .read_evidence(&voice.audio_ref)
                    .unwrap(),
                &wav,
                "C8_CRASH_AUDIO_BYTES"
            );
            assert_eq!(
                &*owner
                    .owner()
                    .unwrap()
                    .store()
                    .unwrap()
                    .read_evidence(voice.playhead_log_ref.as_ref().unwrap())
                    .unwrap(),
                &log,
                "C8_CRASH_LOG_BYTES"
            );
            cache_transcript(
                owner.config.data_dir.as_ref().unwrap(),
                &upload,
                "make this warmer",
            );
        }
        let saved = transcribe(&client, &upload.note);
        assert_eq!(saved.text, "make this warmer");
        assert!(
            saved.voice.original_asr_ref.is_some(),
            "C8_ASR_AFTER_RESTART"
        );
        let generation = reopened
            .owner
            .upgrade()
            .unwrap()
            .lock()
            .unwrap()
            .owner()
            .unwrap()
            .metadata_generation()
            .unwrap();
        accepted(
            client
                .request(HostCommand::VoiceStatus { note: upload.note })
                .unwrap(),
        );
        assert_eq!(
            reopened
                .owner
                .upgrade()
                .unwrap()
                .lock()
                .unwrap()
                .owner()
                .unwrap()
                .metadata_generation()
                .unwrap(),
            generation,
            "C8_ASR_PUBLISHES_ONCE"
        );
    }

    fn hold_completed_transcript(host: &WriterHost, upload: &VoiceUpload) {
        let client = host.client();
        let owner = host.owner.upgrade().unwrap();
        let blocker = owner
            .lock()
            .unwrap()
            .owner()
            .unwrap()
            .voice_note(&upload.note)
            .unwrap();
        start_transcription(&client, &upload.note);
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let child_entered = Arc::clone(&entered);
        let child_release = Arc::clone(&release);
        let worker = thread::spawn(move || {
            blocker
                .hold_slot_probe(&child_entered, &child_release)
                .unwrap();
        });
        entered.wait();
        let deadline = Instant::now() + Duration::from_secs(15);
        let reply = loop {
            let reply = client.request(HostCommand::VoiceStatus {
                note: upload.note.clone(),
            });
            if reply.is_err()
                || !owner.lock().unwrap().voice_jobs[&upload.note].is_running()
                || Instant::now() > deadline
            {
                break reply;
            }
            thread::sleep(Duration::from_millis(10));
        };
        let busy = {
            let mut host = owner.lock().unwrap();
            let mut job = host.voice_jobs.remove(&upload.note).unwrap();
            let result = job.submit_pending(host.owner_mut().unwrap());
            host.voice_jobs.insert(upload.note.clone(), job);
            result
        };
        release.wait();
        worker.join().unwrap();
        assert!(
            Instant::now() < deadline,
            "the worker never delivered its result"
        );
        assert_eq!(reply.unwrap().error.unwrap().code, "unsettled");
        assert!(matches!(busy, Err(BundleError::Unsettled)), "{busy:?}");
    }

    #[test]
    fn c8_completed_asr_kept_on_unsettled() {
        let (_temp, host, refs) = fixture();
        let client = host.client();
        let (upload, wav, log) = descriptor(&client, snapshot(&host), &refs, false);
        send(&client, &upload, &wav, &log);
        let owner = host.owner.upgrade().unwrap();
        cache_transcript(
            owner.lock().unwrap().config.data_dir.as_ref().unwrap(),
            &upload,
            "retain completed words",
        );
        let _inference = inference_slot();
        hold_completed_transcript(&host, &upload);
        let generation = || {
            owner
                .lock()
                .unwrap()
                .owner()
                .unwrap()
                .metadata_generation()
                .unwrap()
        };
        let before = generation();
        let request = HostCommand::VoiceStatus { note: upload.note };
        let status = accepted(client.request(request.clone()).unwrap())
            .voice
            .unwrap();
        assert_eq!(
            status.text, "retain completed words",
            "C8_COMPLETION_RETRIED"
        );
        assert_eq!(status.progress, "Transcript ready");
        accepted(client.request(request).unwrap());
        assert_eq!(generation(), before + 1);
    }

    fn choose_text(client: &HostClient, upload: &VoiceUpload) -> HostCommand {
        let (text_ref, grant) = transcript_choice(client, upload, b"my own words");
        HostCommand::ChooseTranscript {
            envelope: grant.envelope,
            note: upload.note.clone(),
            text_ref,
        }
    }

    fn assert_chosen(reply: HostReply) {
        let status = accepted(reply).voice.unwrap();
        assert_eq!(status.text, "my own words");
        assert!(status.voice.original_asr_ref.is_none());
        assert_eq!(status.progress, "Transcript ready");
        assert!(!status.awaiting_model);
    }

    #[test]
    fn choosing_text_supersedes_unpublished_words_and_model_prompts() {
        let _inference = inference_slot();
        for cached in [true, false] {
            let (_temp, host, refs) = fixture();
            let client = host.client();
            let (upload, wav, log) = descriptor(&client, snapshot(&host), &refs, false);
            send(&client, &upload, &wav, &log);
            let owner = host.owner.upgrade().unwrap();
            if cached {
                cache_transcript(
                    owner.lock().unwrap().config.data_dir.as_ref().unwrap(),
                    &upload,
                    "unpublished words",
                );
            }
            hold_completed_transcript(&host, &upload);
            assert_chosen(client.request(choose_text(&client, &upload)).unwrap());
            assert_chosen(
                client
                    .request(HostCommand::VoiceStatus {
                        note: upload.note.clone(),
                    })
                    .unwrap(),
            );
            assert!(!owner.lock().unwrap().voice_jobs.contains_key(&upload.note));
            start_transcription(&client, &upload.note);
        }
    }

    fn refuse_start(host: &WriterHost, note: &NoteId, held_bytes: u64) -> HostReply {
        let client = host.client();
        let owner = host.owner.upgrade().unwrap();
        let held = {
            let owner = owner.lock().unwrap();
            let store = owner.owner().unwrap().store().unwrap();
            store.reserve_decoder_for_fixture(held_bytes).unwrap()
        };
        let error = client
            .request(HostCommand::StartTranscription { note: note.clone() })
            .unwrap()
            .error
            .expect("the host skipped the start");
        assert!(error.message.contains("decoder bytes"), "{error:?}");
        drop(held);
        client
            .request(HostCommand::VoiceStatus { note: note.clone() })
            .unwrap()
    }

    #[test]
    fn failed_spawn_preserves_the_chosen_transcript() {
        let (_temp, host, refs) = fixture();
        let client = host.client();
        let (upload, wav, log) = descriptor(&client, snapshot(&host), &refs, false);
        send(&client, &upload, &wav, &log);
        assert!(transcribe(&client, &upload.note).awaiting_model);
        assert_chosen(client.request(choose_text(&client, &upload)).unwrap());

        let _inference = inference_slot();
        assert_chosen(refuse_start(&host, &upload.note, 3 << 30));
        start_transcription(&client, &upload.note);
        assert!(wait_for_transcription(&client, &upload.note).awaiting_model);
        let refused = accepted(refuse_start(&host, &upload.note, 3 << 30));
        assert!(refused.voice.unwrap().awaiting_model);
    }

    fn hold_transcription(
        host: &WriterHost,
        note: &NoteId,
        data: std::path::PathBuf,
    ) -> mpsc::Sender<()> {
        let (entered, waiting) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        kinewright_media::voice_note::hold_voice_delivery_for_fixture(data.clone(), move || {
            entered.send(()).unwrap();
            let _ = resume.recv_timeout(Duration::from_secs(30));
        });
        let owner = host.owner.upgrade().unwrap();
        let original = owner.lock().unwrap().config.data_dir.replace(data);
        start_transcription(&host.client(), note);
        owner.lock().unwrap().config.data_dir = original;
        waiting.recv_timeout(Duration::from_secs(15)).unwrap();
        release
    }

    #[test]
    fn choosing_text_supersedes_a_running_job_even_if_it_fails() {
        let _inference = inference_slot();
        let (temp, host, refs) = fixture();
        let client = host.client();
        let (upload, wav, log) = descriptor(&client, snapshot(&host), &refs, false);
        send(&client, &upload, &wav, &log);
        let blocked = temp.path("blocked-data");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let release = hold_transcription(&host, &upload.note, blocked);
        assert_chosen(client.request(choose_text(&client, &upload)).unwrap());
        let status = HostCommand::VoiceStatus {
            note: upload.note.clone(),
        };
        assert_chosen(client.request(status.clone()).unwrap());
        release.send(()).unwrap();
        let owner = host.owner.upgrade().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            assert_chosen(client.request(status.clone()).unwrap());
            if !owner
                .lock()
                .unwrap()
                .voice_jobs
                .get(&upload.note)
                .is_some_and(voice::Job::is_running)
            {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn choosing_text_allows_an_immediate_retry_while_the_old_worker_finishes() {
        let _inference = inference_slot();
        let (temp, host, refs) = fixture();
        let client = host.client();
        let key = snapshot(&host);
        let (upload, wav, log) = descriptor(&client, key.clone(), &refs, false);
        send(&client, &upload, &wav, &log);
        let (other, wav, log) = descriptor(&client, key, &refs, true);
        send(&client, &other, &wav, &log);
        let data = temp.path("held");
        cache_transcript(&data, &upload, "discard these words");
        for _ in 0..2 {
            let release = hold_transcription(&host, &upload.note, data.clone());
            let choice = choose_text(&client, &upload);
            assert_chosen(client.request(choice.clone()).unwrap());
            assert_chosen(refuse_start(&host, &upload.note, 1 << 30));
            start_transcription(&client, &upload.note);
            let replay = accepted(client.request(choice).unwrap()).voice.unwrap();
            assert_eq!(replay.progress, "Transcribing…");
            assert_eq!(replay.text, "my own words");
            let full = client
                .request(HostCommand::StartTranscription {
                    note: other.note.clone(),
                })
                .unwrap()
                .error
                .unwrap();
            assert_eq!(full.code, "storage_backpressure", "{full:?}");
            release.send(()).unwrap();
            let retried = wait_for_transcription(&client, &upload.note);
            assert!(retried.awaiting_model, "{}", retried.progress);
            assert_eq!(retried.text, "my own words");
            assert!(retried.voice.original_asr_ref.is_none());
        }
    }

    #[test]
    fn choosing_text_settles_a_saving_transcript_once() {
        let _inference = inference_slot();
        let (_temp, host, refs) = fixture();
        let client = host.client();
        let (upload, wav, log) = descriptor(&client, snapshot(&host), &refs, false);
        send(&client, &upload, &wav, &log);
        let owner = host.owner.upgrade().unwrap();
        cache_transcript(
            owner.lock().unwrap().config.data_dir.as_ref().unwrap(),
            &upload,
            "original words",
        );
        hold_completed_transcript(&host, &upload);
        let choice = choose_text(&client, &upload);
        let space = |bytes| {
            owner
                .lock()
                .unwrap()
                .owner()
                .unwrap()
                .store()
                .unwrap()
                .free_space_probe(bytes)
                .unwrap();
        };
        let generation = || {
            owner
                .lock()
                .unwrap()
                .owner()
                .unwrap()
                .metadata_generation()
                .unwrap()
        };
        space(Some(0));
        let status = HostCommand::VoiceStatus {
            note: upload.note.clone(),
        };
        let error = client.request(status.clone()).unwrap().error.unwrap();
        space(None);
        assert_eq!(error.code, "storage_backpressure", "{error:?}");
        let saved = accepted(client.request(choice).unwrap()).voice.unwrap();
        assert_eq!(saved.progress, "Transcript ready");
        assert_eq!(saved.text, "my own words");
        assert!(saved.voice.original_asr_ref.is_some());
        let committed = generation();
        let polled = accepted(client.request(status).unwrap()).voice.unwrap();
        assert_eq!(polled.voice, saved.voice);
        assert_eq!(polled.progress, saved.progress);
        assert_eq!(polled.text, saved.text);
        assert_eq!(generation(), committed);
        assert!(!owner.lock().unwrap().voice_jobs.contains_key(&upload.note));
    }

    #[test]
    fn replaying_a_choice_keeps_the_later_explicit_retry() {
        let (_temp, host, refs) = fixture();
        let client = host.client();
        let (upload, wav, log) = descriptor(&client, snapshot(&host), &refs, false);
        send(&client, &upload, &wav, &log);
        assert!(transcribe(&client, &upload.note).awaiting_model);
        let choice = choose_text(&client, &upload);
        assert_chosen(client.request(choice.clone()).unwrap());
        let retry = transcribe(&client, &upload.note);
        assert_eq!(retry.text, "my own words");
        assert!(retry.awaiting_model);
        let replayed = accepted(client.request(choice).unwrap()).voice.unwrap();
        assert_eq!(replayed.text, retry.text);
        assert!(replayed.awaiting_model);
        let again = choose_text(&client, &upload);
        assert_chosen(client.request(again).unwrap());
        assert_chosen(
            client
                .request(HostCommand::VoiceStatus {
                    note: upload.note.clone(),
                })
                .unwrap(),
        );
    }

    include!("voice_te13_fix5_tests.rs");
}
