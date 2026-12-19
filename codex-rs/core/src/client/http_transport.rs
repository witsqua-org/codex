//! Scope the routing token and HTTP pool to one owner and turn. Rebuild and sign every request.
//! WitLex fork: without a routing token the pool also outlives the turn ([`IdleResponsesTransport`]).

use super::CurrentClientSetup;
use codex_api::ReqwestTransport;
use codex_http_client::ClientRouteClass;
use codex_http_client::HttpClient;
use codex_http_client::HttpClientFactory;
use codex_http_client::HttpClientReuseKey;
use codex_login::AuthOwner;
use codex_login::default_client::ClientRedirectPolicy;
use codex_login::default_client::create_client_for_route_with_settings;
use codex_login::default_client::default_headers;
use codex_model_provider::ResponsesConnectionKey;
use codex_protocol::error::Result;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use tokio::sync::oneshot;

pub(crate) struct ResponsesTurnState {
    pub(super) owner: Option<AuthOwner>,
    pub(super) token: Arc<OnceLock<String>>,
    pub(super) http: ResponsesTransportCache,
}

impl ResponsesTurnState {
    pub(crate) fn new(owner: Option<AuthOwner>, token: Option<String>) -> Self {
        Self {
            owner,
            token: Arc::new(token.map(OnceLock::from).unwrap_or_default()),
            http: ResponsesTransportCache::default(),
        }
    }

    /// WitLex fork: start the turn with the session's idle pool (see [`IdleResponsesTransport`]).
    pub(crate) fn with_idle_http(mut self, idle: &IdleResponsesTransport) -> Self {
        self.http = idle.take(self.owner.as_ref());
        self
    }
}

/// WitLex fork: the Responses HTTP pool kept between the turns of one session.
///
/// Upstream drops the pool with its turn, so every turn opens a new connection. Here the pool
/// waits with its auth owner for the session's next turn of the same, still current owner, and
/// [`ResponsesTransportCache::for_request`] still checks it as within a turn: the proxy and trust
/// settings, provider, auth revision, runtime, redirects, factory and default headers, and that
/// the last stream completed. The routing token is never carried: a turn that received one
/// (`x-codex-turn-state`, sticky routing) keeps upstream's per-turn pool too.
#[derive(Default)]
pub(crate) struct IdleResponsesTransport(
    StdMutex<Option<(Option<AuthOwner>, ResponsesTransportCache)>>,
);

impl IdleResponsesTransport {
    fn take(&self, owner: Option<&AuthOwner>) -> ResponsesTransportCache {
        let idle = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        match idle {
            Some((idle_owner, http))
                if idle_owner.as_ref() == owner && owner.is_none_or(AuthOwner::is_current) =>
            {
                http
            }
            _ => ResponsesTransportCache::default(),
        }
    }

    /// Keeps the turn's pool unless the turn used sticky routing or its owner is no longer current.
    pub(crate) fn keep(&self, turn: &mut ResponsesTurnState) {
        if turn.http.0.is_none()
            || turn.token.get().is_some()
            || turn.owner.as_ref().is_some_and(|owner| !owner.is_current())
        {
            return;
        }
        let http = std::mem::take(&mut turn.http);
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((turn.owner.clone(), http));
    }
}

/// Whether transport preparation could have yielded to another turn.
#[derive(PartialEq, Eq)]
pub(super) enum TransportPreparation {
    Immediate,
    Blocking,
}

/// Keep the unused cache small on turns that use WebSockets exclusively.
#[derive(Default)]
pub(super) struct ResponsesTransportCache(Option<Box<CachedTransport>>);

struct CachedTransport {
    key: TransportKey,
    client: HttpClient,
    settings: Arc<HttpClientReuseKey>,
    completed: Option<oneshot::Receiver<()>>,
}

#[derive(PartialEq, Eq)]
struct TransportKey {
    connection: ResponsesConnectionKey,
    runtime_id: Option<String>,
    redirects: ClientRedirectPolicy,
    factory: HttpClientFactory,
}

impl ResponsesTransportCache {
    /// A failed open, early EOF or cancellation leaves the receiver unsignalled.
    pub(super) fn start_request(&mut self) -> Option<oneshot::Sender<()>> {
        let cached = self.0.as_mut()?;
        let (tx, rx) = oneshot::channel();
        cached.completed = Some(rx);
        Some(tx)
    }

    pub(super) async fn for_request(
        &mut self,
        setup: &CurrentClientSetup,
    ) -> Result<(ReqwestTransport, TransportPreparation)> {
        let key = TransportKey {
            connection: ResponsesConnectionKey::new(&setup.api_provider, setup.auth_revision),
            runtime_id: setup.runtime_id.clone(),
            redirects: setup.http_redirect_policy(),
            factory: setup.http_client_factory.clone(),
        };
        let mut previous = self.0.take();
        let settings = key.factory.reuse_key().await;
        if let Some(cached) = &mut previous
            && settings.as_ref() == Some(cached.settings.as_ref())
            && cached.key == key
            && cached
                .completed
                .as_mut()
                .is_none_or(|rx| rx.try_recv().is_ok())
            && cached.client.has_default_headers(&default_headers())
        {
            let client = cached.client.clone();
            self.0 = previous;
            // On macOS even a cache hit waits for the proxy and trust checks.
            let preparation = if cfg!(target_os = "macos") {
                TransportPreparation::Blocking
            } else {
                TransportPreparation::Immediate
            };
            return Ok((ReqwestTransport::from_http_client(client), preparation));
        }

        drop(previous);
        // Proxy discovery may outlive cancellation. Keep it off the runtime
        // without holding the shared client-build permit across unrelated turns.
        let factory = key.factory.clone();
        let url = setup.api_provider.url_for_path("/responses");
        let settings = settings.map(Arc::new);
        let build_settings = settings.clone();
        let client = tokio::task::spawn_blocking(move || {
            create_client_for_route_with_settings(
                &factory,
                &url,
                ClientRouteClass::Api,
                key.redirects,
                build_settings,
            )
        })
        .await?
        .map_err(std::io::Error::from)?;
        if let Some(settings) = settings {
            self.0 = Some(Box::new(CachedTransport {
                key,
                client: client.clone(),
                settings,
                completed: None,
            }));
        }
        Ok((
            ReqwestTransport::from_http_client(client),
            TransportPreparation::Blocking,
        ))
    }
}

// WitLex fork: lets tests tell one cached pool from a rebuilt one.
#[cfg(test)]
impl ResponsesTransportCache {
    pub(super) fn cached_settings(&self) -> Option<Arc<HttpClientReuseKey>> {
        self.0.as_ref().map(|cached| Arc::clone(&cached.settings))
    }
}
