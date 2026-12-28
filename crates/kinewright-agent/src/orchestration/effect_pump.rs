//! The only persisted-effect executor. H1 decisions finish before native work.
//! C4 supplies task endpoints; C5 supplies qualified profiles. Neither changes
//! the charge/recovery path. The production connector registry remains empty.
#![allow(dead_code, reason = "C4/C5 supply qualified endpoint/profile ports")]
#![allow(clippy::missing_errors_doc)]
use crate::orchestration::{
    AdmittedAttempt,
    adapters::{CertifiedConnectorProfile, GuardianLauncher},
    orchestration_records::{EffectId, ExecutionIdentity, RunId, RunOutcome},
};
use crate::{
    execution_claim::MachineClaim,
    native_launcher::NativeGuardianLauncher,
    writer_host::{HostAuth, HostCommandOwner},
};
use kinewright_core::{AgentError, AgentEvent, AgentSession};
use std::{
    collections::BTreeMap,
    io,
    num::NonZeroU64,
    sync::{Arc, Mutex, Weak},
    time::Instant,
};

pub(crate) trait ProfileFactory: Send + Sync {
    fn bind(&self, attempt: &AdmittedAttempt) -> io::Result<CertifiedConnectorProfile>;
    fn bind_for_task(
        &self,
        _attempt: &AdmittedAttempt,
        _endpoint: &str,
    ) -> io::Result<CertifiedConnectorProfile> {
        Err(io::Error::other(
            "a profile bound to the host task endpoint is required",
        ))
    }
}

struct HistoryCleanup {
    identity: ExecutionIdentity,
    effect: EffectId,
    error: io::Error,
    since: Instant,
}

/// Driven by the existing `session::pump_session` through nonblocking Studio
/// polling. It adds no event wait loop or serialized-host process launch.
pub(crate) struct EffectPump<L: GuardianLauncher = NativeGuardianLauncher> {
    host: Weak<Mutex<HostCommandOwner>>,
    producer: HostAuth,
    run: RunId,
    launcher: L,
    claim: Arc<Mutex<MachineClaim>>,
    profiles: Arc<dyn ProfileFactory>,
    ceiling: Option<NonZeroU64>,
    active: BTreeMap<crate::orchestration::orchestration_records::AttemptId, Box<dyn AgentSession>>,
    sender: crate::protocol::limits::EventSender,
    events: crossbeam_channel::Receiver<AgentEvent>,
    history_cleanup: Option<HistoryCleanup>,
    observed: Instant,
    opened: bool,
    #[cfg(any(test, feature = "test-util"))]
    native_event_observer:
        Option<Arc<dyn Fn(crossbeam_channel::Receiver<AgentEvent>) + Send + Sync>>,
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) before_preparation: Option<PreparationHook>,
}
#[cfg(any(test, feature = "test-util"))]
type PreparationHook =
    Arc<dyn Fn(&ExecutionIdentity) -> Result<(), crate::writer_host::HostError> + Send + Sync>;
impl EffectPump {
    pub(crate) fn new(
        host: &Arc<Mutex<HostCommandOwner>>,
        producer: HostAuth,
        run: RunId,
        launcher: NativeGuardianLauncher,
        profiles: Arc<dyn ProfileFactory>,
        ceiling: Option<NonZeroU64>,
    ) -> Self {
        Self::with_launcher(
            host,
            producer,
            run,
            launcher.claim.clone(),
            launcher,
            profiles,
            ceiling,
        )
    }
}
impl<L: GuardianLauncher> EffectPump<L> {
    pub(crate) fn with_launcher(
        host: &Arc<Mutex<HostCommandOwner>>,
        producer: HostAuth,
        run: RunId,
        claim: Arc<Mutex<MachineClaim>>,
        launcher: L,
        profiles: Arc<dyn ProfileFactory>,
        ceiling: Option<NonZeroU64>,
    ) -> Self {
        let (sender, events) = crate::protocol::limits::event_channel();
        Self {
            host: Arc::downgrade(host),
            producer,
            run,
            launcher,
            claim,
            profiles,
            ceiling,
            active: BTreeMap::new(),
            sender,
            events,
            history_cleanup: None,
            observed: Instant::now(),
            opened: false,
            #[cfg(any(test, feature = "test-util"))]
            native_event_observer: None,
            #[cfg(any(test, feature = "test-util"))]
            before_preparation: None,
        }
    }
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn set_native_event_observer(
        &mut self,
        observer: Arc<dyn Fn(crossbeam_channel::Receiver<AgentEvent>) + Send + Sync>,
    ) {
        self.native_event_observer = Some(observer);
    }
    fn drain_events(&mut self) -> io::Result<()> {
        // Drain bounded child channels on the SAME owner pump. Raw usage is
        // already H1-published before these legacy display events are parsed.
        let mut done = Vec::new();
        for (attempt, session) in &self.active {
            for event in session.events().try_iter().take(32) {
                if event == AgentEvent::Done {
                    done.push(attempt.clone());
                    break;
                }
                if !matches!(event, AgentEvent::Cost { .. }) && self.sender.send(event).is_err() {
                    return Err(io::Error::other("effect event capacity"));
                }
            }
        }
        for attempt in done {
            self.active.remove(&attempt);
        }
        Ok(())
    }
    fn observe_clock(
        &mut self,
        host: &mut HostCommandOwner,
        state: &crate::orchestration::orchestration_records::RunProjection,
        identity: &ExecutionIdentity,
        ready: bool,
    ) -> io::Result<u64> {
        let accounting = host
            .native_accounting(state)
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("run clock missing"))?;
        let wall = crate::writer_host::spending::unix_ms();
        let trusted = wall.is_ok();
        let now = wall.unwrap_or(accounting.last_unix_ms);
        let delta = u64::try_from(self.observed.elapsed().as_millis()).map_err(io::Error::other)?;
        let clock_due = !trusted
            || now < accounting.last_unix_ms
            || now >= accounting.deadline_unix_ms
            || accounting.elapsed_ms.saturating_add(delta)
                >= kinewright_project::orchestration_accounting::RUN_MILLIS;
        if delta >= 30_000 || ready || !self.opened || clock_due {
            host.change_spending(
                &self.producer,
                identity,
                crate::writer_host::native_invocation::SpendingChange::Clock,
                crate::protocol::limits::usage::ClockObservation {
                    unix_ms: now,
                    monotonic_delta_ms: delta,
                    trusted,
                },
            )
            .map_err(io::Error::other)?;
            self.observed = Instant::now();
        }
        self.opened = true;
        Ok(now)
    }
    fn launch_reserved(
        &self,
        owner: &Arc<Mutex<HostCommandOwner>>,
        attempt: AdmittedAttempt,
        effect: &EffectId,
        kind: crate::orchestration::adapters::SendKind,
        now: u64,
        plan: &crate::writer_host::provider_readiness::ReadinessPlan,
    ) -> io::Result<Box<dyn AgentSession>> {
        let identity = attempt.identity();
        #[cfg(any(test, feature = "test-util"))]
        if let Some(before) = &self.before_preparation {
            before(identity).map_err(crate::writer_host::task_preparation::preparation_refusal)?;
        }
        if let Some(limit) = self.ceiling {
            owner
                .lock()
                .map_err(|_| io::Error::other("host owner poisoned"))?
                .change_spending(
                    &self.producer,
                    identity,
                    crate::writer_host::native_invocation::SpendingChange::Ceiling(limit.get()),
                    crate::protocol::limits::usage::ClockObservation {
                        unix_ms: now,
                        monotonic_delta_ms: 0,
                        trusted: true,
                    },
                )
                .map_err(io::Error::other)?;
        }
        owner
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?
            .prepare_task_endpoint(
                &self.producer,
                &identity.run,
                &identity.task,
                &identity.attempt,
                std::time::Duration::from_secs(3600),
            )
            .map_err(crate::writer_host::task_preparation::preparation_refusal)?;
        let profile = self.profiles.bind(&attempt)?;
        let provider = profile.selection().connector;
        crate::writer_host::provider_readiness::check_bound(owner, &self.run, plan, &provider)?;
        let mut host = owner
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?;
        plan.current(&mut host, &self.run)?;
        let invocation = host
            .charge_native_invocation(
                &self.producer,
                &attempt,
                profile,
                effect,
                kind,
                crate::writer_host::spending::unix_ms().map_err(io::Error::other)?,
            )
            .map_err(io::Error::other)?;
        drop(host);

        self.launcher
            .launch(attempt, invocation)
            .map_err(|e| e.0)
            .map(crate::orchestration::adapters::ContainedSession::into_session)
    }
    pub(crate) fn reconcile_failure(
        &mut self,
        owner: &Arc<Mutex<HostCommandOwner>>,
        identity: &ExecutionIdentity,
        effect: &EffectId,
        error: io::Error,
        since: Instant,
    ) -> io::Result<()> {
        use crate::writer_host::provider_readiness::host_refusal_code;
        let mut claim = self
            .claim
            .lock()
            .map_err(|_| io::Error::other("machine claim poisoned"))?;
        if let Err(cleanup) = reconcile_attempt(owner, &mut claim, &self.producer, identity) {
            // Task preparation, prompt reads and the checkpoint for an unsent
            // attempt share one workspace. Retry retirement with the same proof
            // checks, before reserving any more work on this pump. Leave a
            // persistent blockage to the existing recovery path after 5 s.
            if host_refusal_code(&error) == Some("history_backpressure")
                && host_refusal_code(&cleanup) == Some("history_backpressure")
                && since.elapsed() < std::time::Duration::from_secs(5)
            {
                self.history_cleanup = Some(HistoryCleanup {
                    identity: identity.clone(),
                    effect: effect.clone(),
                    error,
                    since,
                });
                return Ok(());
            }
            return Err(io::Error::other(format!(
                "{error}; cleanup_blocked: {cleanup}"
            )));
        }
        let state = owner
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?
            .spending_scope(&self.producer, &self.run)
            .map_err(io::Error::other)?;
        // Stop can dispose of the request during cleanup. Keep draining the
        // other sessions once this attempt has retired.
        if state.outcome != RunOutcome::Pending
            && host_refusal_code(&error) == Some("history_backpressure")
        {
            return Ok(());
        }
        let resumable = state.effects.iter().any(|entry| {
            entry.id == *effect
                && matches!(
                    entry.state,
                    crate::orchestration::orchestration_records::EffectState::Pending
                )
        });
        if let Some(failure) = error.get_ref().and_then(|e| {
            e.downcast_ref::<crate::writer_host::task_preparation::PreparationRefusal>()
        }) {
            if !resumable {
                return Err(io::Error::other(failure.kind.words()));
            }
            owner
                .lock()
                .map_err(|_| io::Error::other("host owner poisoned"))?
                .preparation_failed(&self.producer, identity, failure.kind)
                .map_err(io::Error::other)?;
            return Ok(());
        }
        crate::writer_host::provider_readiness::wait_on_launch_error(
            owner, &self.run, &error, resumable,
        )?;
        if resumable {
            return Ok(());
        }
        Err(error)
    }
    pub(crate) fn tick(&mut self) -> io::Result<()> {
        self.drain_events()?;
        let owner = self
            .host
            .upgrade()
            .ok_or_else(|| io::Error::other("host owner lost"))?;
        let mut host = owner
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?;
        let state = host
            .spending_scope(&self.producer, &self.run)
            .map_err(io::Error::other)?;
        let project = host.spending_project().map_err(io::Error::other)?;
        let identity = state.attempts.first().map_or_else(
            || ExecutionIdentity {
                version: 1,
                project,
                run: self.run.clone(),
                task: state.tasks[0].id.clone(),
                attempt: crate::orchestration::orchestration_records::AttemptId(self.run.0.clone()),
                nonce: self.run.0.clone(),
                owner_instance: self.run.0.clone(),
            },
            |a| a.identity.clone(),
        );
        let accounting = host.native_accounting(&state).map_err(io::Error::other)?;
        let ready = self.active.len() < 3
            && HostCommandOwner::native_launch_candidates(&state).any(|task| {
                !accounting.as_ref().is_some_and(|a| {
                    a.tasks
                        .iter()
                        .any(|t| t.task == task.0 && t.wait_reason.is_some())
                })
            });
        let now = self.observe_clock(&mut host, &state, &identity, ready)?;
        host.clear_due_native_waits(&self.producer, &self.run, now)
            .map_err(io::Error::other)?;
        if let Some(pending) = self.history_cleanup.take() {
            drop(host);
            return self.reconcile_failure(
                &owner,
                &pending.identity,
                &pending.effect,
                pending.error,
                pending.since,
            );
        }
        if state.outcome != RunOutcome::Pending && self.active.is_empty() {
            let _ = self.sender.send(AgentEvent::Done);
            return Ok(());
        }
        // C5 fix 10: with no session of this pump still reporting, a run
        // nothing can wake is shown as interrupted, never left pending.
        if self.active.is_empty()
            && host
                .surface_silent_stall(&self.producer, &self.run)
                .map_err(io::Error::other)?
        {
            return Ok(());
        }
        if !ready {
            return Ok(());
        }
        drop(host);
        self.launch_next(&owner, now)
    }
    fn launch_next(&mut self, owner: &Arc<Mutex<HostCommandOwner>>, now: u64) -> io::Result<()> {
        let plan = match crate::writer_host::provider_readiness::check_run(owner, &self.run) {
            Ok(plan) => plan,
            Err(error) => {
                let mut host = owner
                    .lock()
                    .map_err(|_| io::Error::other("host owner poisoned"))?;
                let state = host
                    .spending_scope(&self.producer, &self.run)
                    .map_err(io::Error::other)?;
                if matches!(
                    state.wait,
                    crate::orchestration::orchestration_records::RunWait::ProviderSettings(_)
                ) {
                    return Ok(());
                }
                return Err(error);
            }
        };
        let mut host = owner
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?;
        let Some((attempt, effect, kind)) = host
            .reserve_native_effect(&self.producer, &self.run)
            .map_err(io::Error::other)?
        else {
            return Ok(());
        };
        let identity = attempt.identity().clone();
        drop(host);
        let launched = self.launch_reserved(owner, attempt, &effect, kind, now, &plan);
        let session = match launched {
            Ok(session) => session,
            Err(error) => {
                return self.reconcile_failure(owner, &identity, &effect, error, Instant::now());
            }
        };
        #[cfg(any(test, feature = "test-util"))]
        if let Some(observer) = &self.native_event_observer {
            observer(session.events());
        }
        let id = identity.attempt;
        self.active.insert(id, session);
        Ok(())
    }
}
impl<L: GuardianLauncher> AgentSession for EffectPump<L> {
    fn send_user_message(&mut self, text: String) -> Result<(), AgentError> {
        // The host's durable command carries the payload. This message only
        // starts its pump; subsequent steering must be persisted by H3 first.
        if !text.is_empty() {
            return Err(AgentError::Protocol(
                "persist steering through the host".into(),
            ));
        }
        self.tick().map_err(|e| AgentError::Protocol(e.to_string()))
    }
    fn poll_runtime_request(
        &mut self,
    ) -> Result<Option<kinewright_core::RuntimeRequest>, AgentError> {
        self.tick()
            .map_err(|e| AgentError::Protocol(e.to_string()))?;
        Ok(None)
    }
    fn events(&self) -> crossbeam_channel::Receiver<AgentEvent> {
        self.events.clone()
    }
    fn interrupt(&mut self) {
        for session in self.active.values_mut() {
            session.interrupt();
        }
    }
}
impl<L: GuardianLauncher> Drop for EffectPump<L> {
    fn drop(&mut self) {
        self.interrupt();
    }
}

/// Called after reopening the host and acquiring `MachineClaim::recover()`. No
/// process is launched. Unknown charged outcomes remain unknown and charged.
pub(crate) fn recover_run(
    host: &Arc<Mutex<HostCommandOwner>>,
    mut claim: MachineClaim,
    run: &RunId,
) -> io::Result<(MachineClaim, HostAuth)> {
    claim.check_run(
        host.lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?
            .spending_project()
            .map_err(io::Error::other)?
            .as_str(),
        run.0.as_str(),
    )?;
    let (producer, state) =
        crate::writer_host::run_inputs::restore(host, run).map_err(io::Error::other)?;
    let retained = claim.recovery_identities().to_vec();
    for native in retained {
        let attempt = host
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?
            .recovery_attempt(&state, &native)
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("private attempt missing from H1"))?;
        reconcile_attempt(host, &mut claim, &producer, &attempt.identity)?;
    }
    for attempt in &state.attempts {
        let current = host
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?
            .spending_scope(&producer, run)
            .map_err(io::Error::other)?;
        if current.attempts.iter().any(|a| {
            a.identity == attempt.identity
                && !matches!(
                    a.state,
                    crate::orchestration::orchestration_records::AttemptState::Retired(_)
                )
        }) {
            reconcile_attempt(host, &mut claim, &producer, &attempt.identity)?;
        }
    }
    if let Some(attempt) = state.attempts.first()
        && state.outcome == RunOutcome::Pending
    {
        let mut owner = host
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?;
        let current = owner
            .spending_scope(&producer, run)
            .map_err(io::Error::other)?;
        let accounting = owner
            .native_accounting(&current)
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("recovery clock missing"))?;
        let wall = crate::writer_host::spending::unix_ms();
        let trusted = wall.is_ok();
        let result = owner.change_spending(
            &producer,
            &attempt.identity,
            crate::writer_host::native_invocation::SpendingChange::Clock,
            crate::protocol::limits::usage::ClockObservation {
                unix_ms: wall.unwrap_or(accounting.last_unix_ms),
                monotonic_delta_ms: 0,
                trusted,
            },
        );
        if let Err(error) = result {
            let persisted = owner
                .spending_scope(&producer, run)
                .map_err(io::Error::other)?;
            if owner
                .native_accounting(&persisted)
                .map_err(io::Error::other)?
                .is_none_or(|r| r.check_clock().is_ok())
                || (persisted.outcome == RunOutcome::Pending
                    && persisted.phase
                        != crate::orchestration::orchestration_records::RunPhase::Paused)
            {
                return Err(io::Error::other(error));
            }
        }
    }
    Ok((
        claim.resume(
            host.lock()
                .map_err(|_| io::Error::other("host owner poisoned"))?
                .spending_project()
                .map_err(io::Error::other)?
                .as_str(),
            run.0.as_str(),
        )?,
        producer,
    ))
}

#[allow(
    clippy::too_many_lines,
    reason = "retirement proof selection and H1-before-private publication are audited together"
)]
pub(crate) fn reconcile_attempt(
    host: &Arc<Mutex<HostCommandOwner>>,
    claim: &mut MachineClaim,
    producer: &HostAuth,
    identity: &ExecutionIdentity,
) -> io::Result<()> {
    use crate::orchestration::orchestration_records::AttemptState;
    claim.check_run(identity.project.as_str(), identity.run.0.as_str())?;
    host.lock()
        .map_err(|_| io::Error::other("host owner poisoned"))?
        .reconcile_native_pending(producer)
        .map_err(io::Error::other)?;
    #[cfg(feature = "test-util")]
    crate::writer_host::studio_runtime::fixture::recovery_barrier()?;
    if retired_without_private(host, claim, producer, identity)? {
        return Ok(());
    }
    let intent = {
        let mut owner = host
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?;
        let state = owner
            .spending_scope(producer, &identity.run)
            .map_err(io::Error::other)?;
        owner
            .native_launch_intent(&state, identity)
            .map_err(io::Error::other)?
    };
    if let Some(intent) = &intent
        && intent.boot_id != crate::guardian::boot_id()?
    {
        let native = crate::native_launcher::native_identity(identity);
        let proof = crate::guardian::RecoveryObserver::reboot_cleanup(native, &intent.boot_id)?;
        host.lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?
            .reconcile_native_effect(
                producer,
                identity,
                &crate::guardian::AttemptRetirementProof::Reboot(&proof),
            )
            .map_err(io::Error::other)?;
        claim.retire_after_reboot(&proof)?;
        return Ok(());
    }
    let native = claim
        .recovery_identities()
        .iter()
        .find(|a| a.attempt == identity.attempt.0.as_str())
        .cloned();
    if let Some(native) = native {
        if !crate::writer_host::native_invocation::same_native_attempt(identity, &native) {
            return Err(io::Error::other("private attempt scope changed"));
        }
        match claim.recovery(&native) {
            Ok(recovery) => {
                let proof = crate::guardian::RecoveryObserver::recover_cleanup(&recovery)?;
                host.lock()
                    .map_err(|_| io::Error::other("host owner poisoned"))?
                    .native_completed(producer, identity, false, &proof)
                    .map_err(io::Error::other)?;
                claim.retire(&proof)?;
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let state = host
                    .lock()
                    .map_err(|_| io::Error::other("host owner poisoned"))?
                    .spending_scope(producer, &identity.run)
                    .map_err(io::Error::other)?;
                if !state.attempts.iter().any(|a| {
                    a.identity == *identity
                        && (a.state == AttemptState::Reserved
                            || matches!(a.state, AttemptState::Retired(_)))
                }) {
                    return Err(io::Error::other(
                        "unbound recovery requires Reserved H1 attempt",
                    ));
                }
                let proof = crate::guardian::RecoveryObserver::unbound_cleanup(claim, &native)?;
                // Retire H1 under proof before deleting private evidence. A crash
                // between these cuts leaves the transport fence available for retry.
                host.lock()
                    .map_err(|_| io::Error::other("host owner poisoned"))?
                    .reconcile_native_effect(
                        producer,
                        identity,
                        &crate::guardian::AttemptRetirementProof::Unbound(&proof),
                    )
                    .map_err(io::Error::other)?;
                claim.retire_unbound(&proof)?;
                return Ok(());
            }
            Err(error) => return Err(error),
        }
    }
    if intent.is_some_and(|intent| !intent.dispatched && intent.native.is_none()) {
        let native = crate::native_launcher::native_identity(identity);
        return host
            .lock()
            .map_err(|_| io::Error::other("host owner poisoned"))?
            .reconcile_native_effect(
                producer,
                identity,
                &crate::guardian::AttemptRetirementProof::NotDispatched(native),
            )
            .map_err(io::Error::other);
    }
    Err(io::Error::other(
        "cleanup pending: private claim missing on this boot; no execution absence proof",
    ))
}

fn retired_without_private(
    host: &Arc<Mutex<HostCommandOwner>>,
    claim: &MachineClaim,
    producer: &HostAuth,
    identity: &ExecutionIdentity,
) -> io::Result<bool> {
    // A durable retirement is an acknowledgment replay, not a new absence claim.
    let private = claim
        .recovery_identities()
        .iter()
        .any(|native| crate::writer_host::native_invocation::same_native_attempt(identity, native));
    if private {
        return Ok(false);
    }
    let mut owner = host
        .lock()
        .map_err(|_| io::Error::other("host owner poisoned"))?;
    let state = owner
        .spending_scope(producer, &identity.run)
        .map_err(io::Error::other)?;
    Ok(owner
        .recovery_attempt(&state, &crate::native_launcher::native_identity(identity))
        .map_err(io::Error::other)?
        .is_some_and(|a| {
            matches!(
                a.state,
                crate::orchestration::orchestration_records::AttemptState::Retired(_)
            )
        }))
}
