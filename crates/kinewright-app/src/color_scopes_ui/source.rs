use std::{
    hash::{DefaultHasher, Hasher},
    io::{self, Write},
    sync::{Arc, Weak},
};

use kinewright_core::{Document, LegacyMediaIdentity, WorkingSpace};
use kinewright_media::owned_io::PlaybackInputs;

use super::ColorScopesState;
use crate::project::ProjectSession;

#[derive(Debug, Default)]
enum Access {
    Legacy(LegacyMediaIdentity),
    Studio(Weak<PlaybackInputs>),
    Renewing,
    #[default]
    Blocked,
}

impl Access {
    fn for_session(session: &ProjectSession) -> Self {
        if session.studio.selection.is_some() {
            return Self::Blocked;
        }
        if let Some(grant) = session.legacy_media() {
            return Self::Legacy(grant.identity());
        }
        match &session.studio.manual_inputs {
            Some(inputs) if inputs.check_local_grant().is_ok() => {
                Self::Studio(Arc::downgrade(inputs))
            }
            Some(_) => Self::Blocked,
            None => Self::Renewing,
        }
    }

    fn same_request(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Legacy(a), Self::Legacy(b)) => a == b,
            (Self::Studio(a), Self::Studio(b)) => a.ptr_eq(b),
            (Self::Renewing, Self::Renewing) | (Self::Blocked, Self::Blocked) => true,
            _ => false,
        }
    }

    fn keeps_reference(&self, next: &Self, session: &ProjectSession) -> bool {
        match (self, next) {
            (Self::Legacy(a), Self::Legacy(b)) => {
                a == b || session.source_admission.source().is_some()
            }
            (Self::Studio(_) | Self::Renewing, Self::Renewing) => true,
            (Self::Studio(_) | Self::Renewing, Self::Studio(inputs)) => {
                inputs.upgrade().is_some_and(|inputs| {
                    let admitted = inputs.document();
                    let view = session.view().as_ref();
                    std::ptr::eq(admitted, view)
                        || (admitted.media_pool == view.media_pool
                            && admitted.lut_assets == view.lut_assets)
                })
            }
            _ => false,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct ScopeSource {
    pub(super) space: WorkingSpace,
    access: Access,
    document: Weak<Document>,
    media: Option<u64>,
}

impl ScopeSource {
    pub(super) fn bind_media(&mut self) {
        if self.media.is_none() {
            self.media = self.document.upgrade().as_deref().and_then(media_key);
        }
    }

    pub(super) fn available(&self) -> bool {
        matches!(self.access, Access::Legacy(_) | Access::Studio(_))
    }
}

impl ColorScopesState {
    pub(super) fn observe_source(&mut self, session: &ProjectSession) {
        let access = Access::for_session(session);
        let document = Arc::downgrade(session.view());
        let same_document = self.source.document.ptr_eq(&document);
        let same_access = self.source.access.same_request(&access);
        if same_document && same_access {
            return;
        }
        let space = session
            .view()
            .color_context
            .management
            .working_reference
            .space;
        // Core can publish a fresh Arc at the same revision on subscription.
        let has_evidence = self.has_reference() || self.has_sample() || self.is_pending();
        let same_media = same_document
            || (has_evidence
                && self
                    .source
                    .media
                    .is_some_and(|key| media_key(session.view()) == Some(key)));
        let compatible = same_media && self.source.space == space;
        if !same_access || !compatible {
            let retain = compatible
                && self.has_reference()
                && self.source.access.keeps_reference(&access, session);
            self.invalidate(retain);
        }
        self.source = ScopeSource {
            space,
            access,
            document,
            media: if same_media { self.source.media } else { None },
        };
    }
}

// Stream the same input namespace checked by PlaybackInputs::with_document.
// The worker still verifies reads.
fn media_key(document: &Document) -> Option<u64> {
    struct Key(DefaultHasher);
    impl Write for Key {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.write(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut key = Key(DefaultHasher::new());
    serde_json::to_writer(&mut key, &(&document.media_pool, &document.lut_assets)).ok()?;
    Some(key.0.finish())
}
