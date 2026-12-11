use crate::{
    adapter::live_routing::{ApplyError, LiveReload, NativeConfig, Update},
    failure::Failure,
    profile::Profile,
    redaction::Redactor,
    routing::Policy,
};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{Mutex, oneshot, watch};
use tokio_util::sync::CancellationToken;

pub(crate) struct SessionRouting {
    adapter: LiveReload,
    committed: Mutex<(Policy, NativeConfig)>,
    lifetime: CancellationToken,
    gateway: watch::Sender<CancellationToken>,
    redactor: Arc<RwLock<Redactor>>,
    revision: AtomicU64,
}

pub(crate) struct AppliedRouting(oneshot::Sender<()>);

impl AppliedRouting {
    pub(crate) fn commit(self) {
        let _ = self.0.send(());
    }
}

impl SessionRouting {
    pub(crate) fn new(
        adapter: LiveReload,
        config: NativeConfig,
        policy: Policy,
        lifetime: CancellationToken,
        redactor: Arc<RwLock<Redactor>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            adapter,
            committed: Mutex::new((policy, config)),
            gateway: watch::channel(lifetime.child_token()).0,
            lifetime,
            redactor,
            revision: AtomicU64::new(0),
        })
    }

    pub(crate) fn prepare(
        &self,
        policy: &Policy,
        profile: Option<&Profile>,
        background_balancing: bool,
    ) -> Option<Update> {
        self.adapter.prepare(policy, profile, background_balancing)
    }

    pub(crate) fn gateway(&self) -> CancellationToken {
        self.gateway.borrow().clone()
    }

    pub(crate) async fn wait_gateway(&self) -> Option<CancellationToken> {
        let mut gateway = self.gateway.subscribe();
        tokio::select! {
            biased;
            _ = self.lifetime.cancelled() => None,
            result = gateway.wait_for(|lease| !lease.is_cancelled()) => result.ok().map(|lease| lease.clone()),
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(crate) async fn stage(
        self: Arc<Self>,
        update: Update,
        cancel: CancellationToken,
        cleanup: watch::Sender<Option<Failure>>,
    ) -> Result<Option<AppliedRouting>, Failure> {
        let (send, receive) = oneshot::channel();
        // Keep ownership of any submitted request after the caller cancels.
        // The lock serializes updates and rollback for this core instance.
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = self.lifetime.cancelled() => {}
                _ = self.update(update, cancel, send) => {}
            }
            drop(cleanup);
        });
        receive.await.map_err(|_| Failure::interrupted())?
    }

    async fn update(
        &self,
        update: Update,
        cancel: CancellationToken,
        mut result: oneshot::Sender<Result<Option<AppliedRouting>, Failure>>,
    ) {
        let mut current = tokio::select! {
            biased;
            _ = self.lifetime.cancelled() => return,
            _ = cancel.cancelled() => return,
            _ = result.closed() => return,
            current = self.committed.lock() => current,
        };
        let (policy, config) = &mut *current;
        if *policy == update.policy && update.outbound.is_none() {
            let _ = result.send(Ok(None));
            return;
        }
        let _revision = Changing::new(&self.revision);
        let _gateway = update.outbound.as_ref().map(|outbound| {
            self.redactor
                .write()
                .expect("core log redactor")
                .add_config(outbound);
            self.gateway.borrow().cancel();
            GatewayChange(self)
        });
        let target = self.adapter.target(config, &update);
        match self.adapter.apply(config, &target).await {
            Ok(()) => {
                let (commit, decision) = oneshot::channel();
                let _ = result.send(Ok(Some(AppliedRouting(commit))));
                let committed = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => false,
                    decision = decision => decision.is_ok(),
                };
                let settled = if committed {
                    *policy = update.policy;
                    self.adapter.commit(config, target).await
                } else {
                    self.adapter.rollback(config, target).await
                };
                if settled.is_err() {
                    self.lifetime.cancel();
                }
            }
            Err(ApplyError::Rejected(error)) => {
                let _ = result.send(Err(error));
            }
            Err(ApplyError::Unconfirmed(error)) => {
                let _ = result.send(Err(error));
                self.lifetime.cancel();
            }
        }
    }
}

struct GatewayChange<'a>(&'a SessionRouting);

impl Drop for GatewayChange<'_> {
    fn drop(&mut self) {
        self.0.gateway.send_replace(self.0.lifetime.child_token());
    }
}

struct Changing<'a>(&'a AtomicU64);

impl<'a> Changing<'a> {
    fn new(revision: &'a AtomicU64) -> Self {
        revision.fetch_add(1, Ordering::AcqRel);
        Self(revision)
    }
}

impl Drop for Changing<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Release);
    }
}
