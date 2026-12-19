//! Low-level WebSocket plumbing.
//!
//! This module is internal, and may incompatibly change without warning.

#[cfg(not(feature = "browser"))]
use bytes::Bytes;
#[cfg(not(feature = "browser"))]
use futures::TryStreamExt;
use futures::{SinkExt, StreamExt as _};
use futures_channel::mpsc;
use http::uri::{InvalidUri, Scheme, Uri};
use spacetimedb_client_api_messages::websocket as ws;
use spacetimedb_lib::{ConnectionId, bsatn};
#[cfg(not(feature = "browser"))]
use std::fs::File;
#[cfg(not(feature = "browser"))]
use std::io::Write;
#[cfg(not(feature = "browser"))]
use std::mem;
use std::sync::Arc;
#[cfg(not(feature = "browser"))]
use std::sync::Mutex;
#[cfg(not(feature = "browser"))]
use std::time::Duration;
use thiserror::Error;
#[cfg(not(feature = "browser"))]
use tokio::{net::TcpStream, runtime, task::JoinHandle, time::Instant};
#[cfg(feature = "browser")]
use tokio_tungstenite_wasm::{Message as WebSocketMessage, WebSocketStream};
#[cfg(not(feature = "browser"))]
use tokio_websockets::{
    ClientBuilder, Connector, Limits, MaybeTlsStream, Message as WebSocketMessage, WebSocketStream,
};

#[cfg(all(not(feature = "browser"), not(feature = "tokio-websockets-rustls")))]
type NativeSocket = tokio_util::either::Either<TcpStream, tokio::io::BufReader<TcpStream>>;
#[cfg(all(not(feature = "browser"), feature = "tokio-websockets-rustls"))]
type NativeSocket = TcpStream;
#[cfg(not(feature = "browser"))]
type NativeStream = MaybeTlsStream<NativeSocket>;

#[cfg(all(not(feature = "browser"), not(feature = "tokio-websockets-rustls")))]
fn wss_connector() -> Result<Connector, WebSocketError> {
    Ok(Connector::NativeTls(native_tls::TlsConnector::new()?.into()))
}

#[cfg(all(not(feature = "browser"), feature = "tokio-websockets-rustls"))]
fn wss_connector() -> Result<Connector, WebSocketError> {
    use rustls_platform_verifier::BuilderVerifierExt;
    use tokio_rustls::rustls::{ClientConfig, crypto::ring};

    // Select ring locally without changing the application's process-wide provider.
    let config = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(config).into()))
}

#[cfg(not(feature = "streaming-decompression"))]
use crate::compression::decompress_server_message;
#[cfg(not(feature = "browser"))]
use crate::db_connection::debug_log;
use crate::metrics::CLIENT_METRICS;

#[cfg(not(feature = "browser"))]
type WebSocketError = tokio_websockets::Error;
#[cfg(feature = "browser")]
type WebSocketError = tokio_tungstenite_wasm::Error;

#[cfg(not(feature = "browser"))]
fn heartbeat_interval(idle_timeout: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval_at(Instant::now() + idle_timeout, idle_timeout);
    // Decoding/profiling or scheduler stalls can delay this task for multiple
    // periods. Do not replay overdue checks back-to-back: a catch-up tick could
    // otherwise time out a ping before the peer has a chance to answer it.
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval
}

#[cfg(all(test, not(feature = "browser")))]
mod heartbeat_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn missed_heartbeat_ticks_are_not_replayed_in_a_burst() {
        let start = Instant::now();
        let mut interval = heartbeat_interval(Duration::from_secs(30));
        assert!(futures::poll!(Box::pin(interval.tick())).is_pending());

        // Simulate a task that cannot poll its heartbeat for over three periods.
        tokio::time::advance(Duration::from_secs(95)).await;
        assert_eq!(interval.tick().await, start + Duration::from_secs(30));
        assert!(futures::poll!(Box::pin(interval.tick())).is_pending());

        tokio::time::advance(Duration::from_secs(24)).await;
        assert!(futures::poll!(Box::pin(interval.tick())).is_pending());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(interval.tick().await, start + Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn on_time_heartbeats_keep_the_existing_first_delay_and_cadence() {
        let start = Instant::now();
        let mut interval = heartbeat_interval(Duration::from_secs(30));
        for tick in 1..=3 {
            tokio::time::advance(Duration::from_secs(29)).await;
            assert!(futures::poll!(Box::pin(interval.tick())).is_pending());
            tokio::time::advance(Duration::from_secs(1)).await;
            assert_eq!(interval.tick().await, start + Duration::from_secs(tick * 30));
        }
    }
}

#[cfg(all(test, not(feature = "browser")))]
#[tokio::test]
async fn plaintext_transport_runs_the_sdk_message_loop() {
    use tokio::{net::TcpListener, time::timeout};
    use tokio_websockets::{Message, ServerBuilder};
    use ws::common::{Compression, QuerySetId, SERVER_MSG_COMPRESSION_TAG_GZIP};
    use ws::v2::{ClientMessage, InitialConnection, ServerMessage, Unsubscribe};

    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("ws://{}", listener.local_addr().unwrap()).parse().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let server = ServerBuilder::new()
                .add_header(
                    http::header::SEC_WEBSOCKET_PROTOCOL,
                    http::HeaderValue::from_static(ws::v2::BIN_PROTOCOL),
                )
                .unwrap();
            let (handshake, mut sock) = server.accept(stream).await.unwrap();
            assert_eq!(
                handshake.uri().path_and_query().unwrap().as_str(),
                "/v1/database/test/subscribe?compression=Gzip"
            );
            assert_eq!(
                handshake.headers()[http::header::SEC_WEBSOCKET_PROTOCOL],
                ws::v2::BIN_PROTOCOL
            );
            assert!(!handshake.headers().contains_key(http::header::SEC_WEBSOCKET_EXTENSIONS));

            let initial = ServerMessage::InitialConnection(InitialConnection {
                identity: spacetimedb_lib::Identity::ZERO,
                connection_id: ConnectionId::ZERO,
                token: "test".into(),
            });
            let mut encoder =
                flate2::write::GzEncoder::new(vec![SERVER_MSG_COMPRESSION_TAG_GZIP], flate2::Compression::fast());
            encoder.write_all(&bsatn::to_vec(&initial).unwrap()).unwrap();
            sock.send(Message::binary(encoder.finish().unwrap())).await.unwrap();
            // Cross batch boundaries with an oversized frame and a malformed
            // message. Neither should reorder the following valid frames.
            for i in 0..500 {
                if i == 195 {
                    sock.feed(Message::binary(vec![255])).await.unwrap();
                }
                let event = ServerMessage::InitialConnection(InitialConnection {
                    identity: spacetimedb_lib::Identity::ZERO,
                    connection_id: ConnectionId::ZERO,
                    token: format!("{i}:{}", "a".repeat(if i == 217 { 5000 } else { 1 })).into(),
                });
                let mut bytes = vec![ws::common::SERVER_MSG_COMPRESSION_TAG_NONE];
                bytes.extend(bsatn::to_vec(&event).unwrap());
                sock.feed(Message::binary(bytes)).await.unwrap();
            }
            sock.send(Message::ping(Bytes::from_static(b"ping"))).await.unwrap();
            let (mut got_request, mut got_pong) = (false, false);
            while !(got_request && got_pong) {
                match sock.next().await.unwrap().unwrap() {
                    message if message.is_binary() => {
                        assert!(matches!(
                            bsatn::from_slice::<ClientMessage>(message.as_payload()).unwrap(),
                            ClientMessage::Unsubscribe(Unsubscribe { request_id: 42, .. })
                        ));
                        got_request = true;
                    }
                    message if message.is_pong() => {
                        assert_eq!(&message.as_payload()[..], b"ping");
                        got_pong = true;
                    }
                    message => panic!("unexpected message: {message:?}"),
                }
            }
        });
        let connection = WsConnection::connect(
            uri,
            "test",
            Some("test-token"),
            None,
            WsParams {
                compression: Compression::Gzip,
                confirmed: None,
            },
        )
        .await
        .unwrap();
        let (task, mut incoming, outgoing) = connection.spawn_message_loop(&runtime::Handle::current(), None, None);
        outgoing
            .unbounded_send(ClientMessage::Unsubscribe(Unsubscribe {
                request_id: 42,
                query_set_id: QuerySetId::new(1),
                flags: Default::default(),
            }))
            .unwrap();
        assert!(matches!(
            incoming.next().await,
            Some(ServerMessage::InitialConnection(initial)) if &*initial.token == "test"
        ));
        for i in 0..500 {
            assert!(matches!(
                incoming.next().await,
                Some(ServerMessage::InitialConnection(initial)) if initial.token.starts_with(&format!("{i}:"))
            ));
        }
        server.await.unwrap();
        task.await.unwrap();
    })
    .await
    .unwrap();
}

#[derive(Error, Debug, Clone)]
pub enum UriError {
    #[error("Unknown URI scheme {scheme}, expected http, https, ws or wss")]
    UnknownUriScheme { scheme: String },

    #[error("Expected a URI without a query part, but found {query}")]
    UnexpectedQuery { query: String },

    #[error(transparent)]
    InvalidUri {
        // `Arc` is required for `Self: Clone`, as `http::uri::InvalidUri: !Clone`.
        source: Arc<http::uri::InvalidUri>,
    },

    #[error(transparent)]
    InvalidUriParts {
        // `Arc` is required for `Self: Clone`, as `http::uri::InvalidUriParts: !Clone`.
        source: Arc<http::uri::InvalidUriParts>,
    },
}

#[derive(Error, Debug, Clone)]
pub enum WsError {
    #[error(transparent)]
    UriError(#[from] UriError),

    #[error("Error in WebSocket connection with {uri}: {source}")]
    WebSocket {
        uri: Uri,
        #[source]
        // `Arc` is required for `Self: Clone`, as WebSocket errors are not cloneable.
        source: Arc<WebSocketError>,
    },

    #[error("Received empty raw message, but valid messages always start with a one-byte compression flag")]
    EmptyMessage,

    #[error("Failed to deserialize WebSocket message: {source}")]
    DeserializeMessage {
        #[source]
        source: bsatn::DecodeError,
    },

    #[error("Failed to decompress WebSocket message with {scheme}: {source}")]
    Decompress {
        scheme: &'static str,
        #[source]
        // `Arc` is required for `Self: Clone`, as `std::io::Error: !Clone`.
        source: Arc<std::io::Error>,
    },

    #[error("Unrecognized compression scheme: {scheme:#x}")]
    UnknownCompressionScheme { scheme: u8 },

    #[cfg(feature = "browser")]
    #[error("Token verification error: {0}")]
    TokenVerification(String),
}

pub(crate) struct WsConnection {
    db_name: Box<str>,
    #[cfg(not(feature = "browser"))]
    sock: WebSocketStream<NativeStream>,
    #[cfg(feature = "browser")]
    sock: WebSocketStream,
}

fn parse_scheme(scheme: Option<Scheme>) -> Result<Scheme, UriError> {
    Ok(match scheme {
        Some(s) => match s.as_str() {
            "ws" | "wss" => s,
            "http" => "ws".parse().unwrap(),
            "https" => "wss".parse().unwrap(),
            unknown_scheme => {
                return Err(UriError::UnknownUriScheme {
                    scheme: unknown_scheme.into(),
                });
            }
        },
        None => "ws".parse().unwrap(),
    })
}

#[derive(Clone, Copy, Default)]
pub(crate) struct WsParams {
    pub compression: ws::common::Compression,
    /// `Some(true)` to enable confirmed reads for the connection,
    /// `Some(false)` to disable them.
    /// `None` to not set the parameter and let the server choose.
    pub confirmed: Option<bool>,
}

#[cfg(not(feature = "browser"))]
fn make_uri(host: Uri, db_name: &str, connection_id: Option<ConnectionId>, params: WsParams) -> Result<Uri, UriError> {
    make_uri_impl(host, db_name, connection_id, params, None)
}

#[cfg(feature = "browser")]
fn make_uri(
    host: Uri,
    db_name: &str,
    connection_id: Option<ConnectionId>,
    params: WsParams,
    token: Option<&str>,
) -> Result<Uri, UriError> {
    make_uri_impl(host, db_name, connection_id, params, token)
}

fn make_uri_impl(
    host: Uri,
    db_name: &str,
    connection_id: Option<ConnectionId>,
    params: WsParams,
    token: Option<&str>,
) -> Result<Uri, UriError> {
    let mut parts = host.into_parts();
    let scheme = parse_scheme(parts.scheme.take())?;
    parts.scheme = Some(scheme);
    let mut path = if let Some(path_and_query) = parts.path_and_query {
        if let Some(query) = path_and_query.query() {
            return Err(UriError::UnexpectedQuery { query: query.into() });
        }
        path_and_query.path().to_string()
    } else {
        "/".to_string()
    };

    // Normalize the path, ensuring it ends with `/`.
    if !path.ends_with('/') {
        path.push('/');
    }

    path.push_str("v1/database/");
    path.push_str(db_name);
    path.push_str("/subscribe");

    // Specify the desired compression for host->client replies.
    match params.compression {
        ws::common::Compression::None => path.push_str("?compression=None"),
        ws::common::Compression::Gzip => path.push_str("?compression=Gzip"),
        ws::common::Compression::Zstd => path.push_str("?compression=Zstd"),
        // The host uses the same default as the sdk,
        // but in case this changes, we prefer to be explicit now.
        ws::common::Compression::Brotli => path.push_str("?compression=Brotli"),
    };

    // Provide the connection ID if the client provided one.
    if let Some(cid) = connection_id {
        // If a connection ID is provided, append it to the path.
        path.push_str("&connection_id=");
        path.push_str(&cid.to_hex());
    }

    // Enable confirmed reads if requested.
    if let Some(confirmed) = params.confirmed {
        path.push_str("&confirmed=");
        path.push_str(if confirmed { "true" } else { "false" });
    }

    // Specify the `token` param if needed
    if let Some(token) = token {
        path.push_str(&format!("&token={token}"));
    }

    parts.path_and_query = Some(path.parse().map_err(|source: InvalidUri| UriError::InvalidUri {
        source: Arc::new(source),
    })?);
    Uri::from_parts(parts).map_err(|source| UriError::InvalidUriParts {
        source: Arc::new(source),
    })
}

#[cfg(feature = "browser")]
async fn fetch_ws_token(host: &Uri, auth_token: &str) -> Result<String, WsError> {
    use gloo_net::http::{Method, RequestBuilder};
    use js_sys::{JSON, Reflect};
    use wasm_bindgen::{JsCast, JsValue};

    let url = format!("{host}v1/identity/websocket-token");

    // helpers to convert gloo_net::Error or JsValue into WsError::TokenVerification
    let gloo_to_ws_err = |e: gloo_net::Error| match e {
        gloo_net::Error::JsError(js_err) => WsError::TokenVerification(js_err.message),
        gloo_net::Error::SerdeError(e) => WsError::TokenVerification(e.to_string()),
        gloo_net::Error::GlooError(msg) => WsError::TokenVerification(msg),
    };
    let js_to_ws_err = |e: JsValue| {
        if let Some(err) = e.dyn_ref::<js_sys::Error>() {
            WsError::TokenVerification(err.message().into())
        } else if let Some(s) = e.as_string() {
            WsError::TokenVerification(s)
        } else {
            WsError::TokenVerification(format!("{e:?}"))
        }
    };

    let res = RequestBuilder::new(&url)
        .method(Method::POST)
        .header("Authorization", &format!("Bearer {auth_token}"))
        .send()
        .await
        .map_err(gloo_to_ws_err)?;

    if !res.ok() {
        return Err(WsError::TokenVerification(format!(
            "HTTP error: {} {}",
            res.status(),
            res.status_text()
        )));
    }

    let body = res.text().await.map_err(gloo_to_ws_err)?;
    let json = JSON::parse(&body).map_err(js_to_ws_err)?;
    let token_js = Reflect::get(&json, &JsValue::from_str("token")).map_err(js_to_ws_err)?;
    token_js
        .as_string()
        .ok_or_else(|| WsError::TokenVerification("`token` parsing failed".into()))
}
/// If `res` evaluates to `Err(e)`, log a warning in the form `"{}: {:?}", $cause, e`.
///
/// Could be trivially written as a function, but macro-ifying it preserves the source location of the log.
#[cfg(not(feature = "browser"))]
macro_rules! maybe_log_error {
    ($extra_logging:expr, $cause:expr, $res:expr) => {
        if let Err(e) = $res {
            let cause = $cause;
            debug_log($extra_logging, |file| writeln!(file, "{}: {:?}", cause, e));
            log::warn!("{}: {:?}", cause, e);
        }
    };
}

#[cfg(not(feature = "browser"))]
mod burst {
    use super::*;
    use tokio_websockets::Payload;

    pub(super) const FRAMES: usize = 192;
    pub(super) const BATCHES: usize = 8;
    pub(super) const MAX_BYTES: usize = 4096;

    pub(super) enum Frame {
        Ready(Result<ws::v2::ServerMessage, WsError>),
        Serial(Payload),
    }

    pub(super) fn decode(frames: Vec<Payload>) -> Vec<Frame> {
        use ws::common::SERVER_MSG_COMPRESSION_TAG_NONE;
        #[cfg(all(feature = "native-small-gzip", not(target_arch = "wasm32")))]
        thread_local! {
            static GZIP: std::cell::RefCell<crate::native_small_gzip::SmallGzip> = Default::default();
        }
        frames
            .into_iter()
            .map(|bytes| {
                if bytes.first() == Some(&SERVER_MSG_COMPRESSION_TAG_NONE) {
                    return Frame::Ready(WsConnection::parse_response(&bytes));
                }
                #[cfg(all(feature = "native-small-gzip", not(target_arch = "wasm32")))]
                if let Some(result) = GZIP.with_borrow_mut(|gzip| gzip.try_decode(&bytes)) {
                    return Frame::Ready(result);
                }
                // A short compressed frame need not have a small decoded size.
                // Keep general decompression on the original serial path.
                Frame::Serial(bytes)
            })
            .collect()
    }

    pub(super) async fn deliver(task: JoinHandle<Vec<Frame>>, tx: &mpsc::UnboundedSender<ws::v2::ServerMessage>) {
        for frame in task.await.expect("frame decoder panicked") {
            let result = match frame {
                Frame::Ready(result) => result,
                Frame::Serial(bytes) => WsConnection::parse_response(&bytes),
            };
            match result {
                Ok(msg) => {
                    if tx.unbounded_send(msg).is_err() {
                        return;
                    }
                }
                Err(err) => log::warn!("Failed to decode binary frame: {err}"),
            }
        }
    }
}

impl WsConnection {
    #[cfg(not(feature = "browser"))]
    pub(crate) async fn connect(
        host: Uri,
        db_name: &str,
        token: Option<&str>,
        connection_id: Option<ConnectionId>,
        params: WsParams,
    ) -> Result<Self, WsError> {
        let uri = make_uri(host, db_name, connection_id, params)?;
        let stream = Self::connect_native_stream(&uri).await?;
        let sock = Self::upgrade_native_stream(uri, stream, token).await?;
        Ok(WsConnection {
            db_name: db_name.into(),
            sock,
        })
    }

    #[cfg(not(feature = "browser"))]
    async fn upgrade_native_stream(
        uri: Uri,
        stream: NativeStream,
        token: Option<&str>,
    ) -> Result<WebSocketStream<NativeStream>, WsError> {
        // TODO(kim): In order to be able to replicate module WASM blobs,
        // `cloud-next` cannot have message / frame size limits. That's
        // obviously a bad default for all other clients, though.
        let mut builder = ClientBuilder::from_uri(uri.clone()).limits(Limits::unlimited());
        builder = builder
            .add_header(
                http::header::SEC_WEBSOCKET_PROTOCOL,
                const { http::HeaderValue::from_static(ws::v2::BIN_PROTOCOL) },
            )
            .map_err(|source| WsError::WebSocket {
                uri: uri.clone(),
                source: Arc::new(source),
            })?;
        if let Some(token) = token {
            let auth = ["Bearer ", token].concat().try_into().unwrap();
            builder = builder
                .add_header(http::header::AUTHORIZATION, auth)
                .map_err(|source| WsError::WebSocket {
                    uri: uri.clone(),
                    source: Arc::new(source),
                })?;
        }
        let (sock, _) = builder.connect_on(stream).await.map_err(|source| WsError::WebSocket {
            uri,
            source: Arc::new(source),
        })?;
        Ok(sock)
    }

    #[cfg(not(feature = "browser"))]
    async fn connect_native_stream(uri: &Uri) -> Result<NativeStream, WsError> {
        // ClientBuilder's default resolver selects only the first DNS result.
        // Connect through Tokio so hosts with both IPv4 and IPv6 addresses retain
        // the SDK's previous fallback behavior.
        let host = uri.host().ok_or_else(|| WsError::WebSocket {
            uri: uri.clone(),
            source: Arc::new(tokio_websockets::Error::CannotResolveHost),
        })?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let port = uri
            .port_u16()
            .unwrap_or(if uri.scheme_str() == Some("wss") { 443 } else { 80 });
        let stream = TcpStream::connect((host, port))
            .await
            .map_err(|source| WsError::WebSocket {
                uri: uri.clone(),
                source: Arc::new(source.into()),
            })?;
        let secure = uri.scheme_str() == Some("wss");
        #[cfg(not(feature = "tokio-websockets-rustls"))]
        let stream = if secure {
            // Read ahead on ciphertext so OpenSSL's short record-header and
            // payload reads can share a TCP read. Writes still pass through.
            NativeSocket::Right(tokio::io::BufReader::with_capacity(16 * 1024, stream))
        } else {
            NativeSocket::Left(stream)
        };
        let connector = if secure {
            wss_connector().map_err(|source| WsError::WebSocket {
                uri: uri.clone(),
                source: Arc::new(source),
            })?
        } else {
            Connector::Plain
        };
        connector.wrap(host, stream).await.map_err(|source| WsError::WebSocket {
            uri: uri.clone(),
            source: Arc::new(source),
        })
    }

    #[cfg(feature = "browser")]
    pub(crate) async fn connect(
        host: Uri,
        db_name: &str,
        token: Option<&str>,
        connection_id: Option<ConnectionId>,
        params: WsParams,
    ) -> Result<Self, WsError> {
        let token = if let Some(auth_token) = token {
            Some(fetch_ws_token(&host, auth_token).await?)
        } else {
            None
        };

        let uri = make_uri(host, db_name, connection_id, params, token.as_deref())?;
        let sock = tokio_tungstenite_wasm::connect_with_protocols(&uri.to_string(), &[ws::v2::BIN_PROTOCOL])
            .await
            .map_err(|source| WsError::WebSocket {
                uri,
                source: Arc::new(source),
            })?;

        Ok(WsConnection {
            db_name: db_name.into(),
            sock,
        })
    }

    pub(crate) fn parse_response(bytes: &[u8]) -> Result<ws::v2::ServerMessage, WsError> {
        #[cfg(feature = "streaming-decompression")]
        {
            crate::streaming_decompression::decode_for_connection(bytes)
        }
        #[cfg(not(feature = "streaming-decompression"))]
        {
            let bytes = &*decompress_server_message(bytes)?;
            bsatn::from_slice(bytes).map_err(|source| WsError::DeserializeMessage { source })
        }
    }

    #[cfg(feature = "browser")]
    pub(crate) fn encode_message(msg: ws::v2::ClientMessage) -> WebSocketMessage {
        WebSocketMessage::Binary(bsatn::to_vec(&msg).unwrap().into())
    }

    #[cfg(not(feature = "browser"))]
    pub(crate) fn encode_message(msg: ws::v2::ClientMessage) -> WebSocketMessage {
        WebSocketMessage::binary(bsatn::to_vec(&msg).unwrap())
    }

    #[cfg(not(feature = "browser"))]
    async fn message_loop(
        mut self,
        incoming_messages: mpsc::UnboundedSender<ws::v2::ServerMessage>,
        outgoing_messages: mpsc::UnboundedReceiver<ws::v2::ClientMessage>,
        extra_logging: Option<Arc<Mutex<File>>>,
        mut capture: Option<crate::payload_capture::PayloadCapture>,
    ) {
        let websocket_received = CLIENT_METRICS.websocket_received.with_label_values(&self.db_name);
        let websocket_received_msg_size = CLIENT_METRICS
            .websocket_received_msg_size
            .with_label_values(&self.db_name);
        let record_metrics = |msg_size: usize| {
            websocket_received.inc();
            websocket_received_msg_size.observe(msg_size as f64);
        };

        // There is a small but plausible chance that a client's socket will not
        // be notified that the remote end has closed the connection, e.g.
        // because of the remote machine being power cycled, or middleboxes
        // misbehaving.
        //
        // Unless the client uses dynamic subscriptions, it will only ever try
        // to read from the socket, and thus not notice the connection closure.
        //
        // For certain types of clients it is crucial to eventually time out
        // such connections, and attempt to reconnect. We don't, however, want
        // to flood the server with `Ping` frames unnecessarily.
        //
        // Instead, we:
        //
        // * Check every `IDLE_TIMEOUT` whether some data has arrived.
        //
        //   - If not, send a `Ping` frame.
        //
        // * Check after another `IDLE_TIMEOUT` whether data has arrived.
        //
        //   - If not, and we were expecting a `Pong` response, consider the
        //     connection bad and exit the loop, thereby closing the socket.
        //
        // Note that the server also initiates `Ping`s, currently at `2 * IDLE_TIMEOUT`.
        // If both ends cannot communicate, we assume the server has already
        // timed out the client, and so don't bother sending a `Close` frame.
        const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
        let mut idle_timeout_interval = heartbeat_interval(IDLE_TIMEOUT);

        let mut idle = true;
        let mut want_pong = false;

        #[cfg(all(feature = "native-small-gzip", not(target_arch = "wasm32")))]
        let mut small_gzip = crate::native_small_gzip::SmallGzip::default();
        let mut outgoing_messages = Some(outgoing_messages);
        use futures::FutureExt;
        let mut queued = None;
        let mut decoders = std::collections::VecDeque::new();
        loop {
            // Await the oldest batch outside select: outgoing traffic must
            // never cancel a partially delivered batch. No waiting to fill.
            if decoders.len() == burst::BATCHES {
                burst::deliver(decoders.pop_front().unwrap(), &incoming_messages).await;
            }
            if queued.is_none() && !decoders.is_empty() {
                queued = tokio::task::unconstrained(self.sock.try_next()).now_or_never();
                if queued.is_none() {
                    while let Some(task) = decoders.pop_front() {
                        burst::deliver(task, &incoming_messages).await;
                    }
                }
            }
            tokio::select! {
                incoming = async {
                    if let Some(item) = queued.take() {
                        return item;
                    }
                    self.sock.try_next().await
                } => match incoming {
                    Ok(None) => {
                        log::info!("Connection closed");
                        break;
                    },

                    Err(e) => {
                        maybe_log_error!(
                            &extra_logging,
                            "Error reading message from read WebSocket stream",
                            Result::<(), _>::Err(e)
                        );
                        break;
                    },

                    Ok(Some(message)) if message.is_binary() => {
                        let bytes = message.into_payload();
                        idle = false;
                        record_metrics(bytes.len());
                        if bytes.len() <= burst::MAX_BYTES && capture.is_none() && extra_logging.is_none() {
                            // Poll only immediately available frames. A bounded
                            // burst may outlast Tokio's cooperative read budget.
                            let mut batch = Vec::new();
                            while batch.len() < burst::FRAMES - 1 {
                                match tokio::task::unconstrained(self.sock.try_next()).now_or_never() {
                                    Some(Ok(Some(m))) if m.is_binary() && m.as_payload().len() <= burst::MAX_BYTES => {
                                        if batch.is_empty() {
                                            batch.reserve(burst::FRAMES);
                                        }
                                        record_metrics(m.as_payload().len());
                                        batch.push(m.into_payload());
                                    }
                                    other => { queued = other; break; }
                                }
                            }
                            if !batch.is_empty() {
                                batch.insert(0, bytes);
                                decoders.push_back(tokio::task::spawn_blocking(move || burst::decode(batch)));
                                continue;
                            }
                        }
                        while let Some(task) = decoders.pop_front() {
                            burst::deliver(task, &incoming_messages).await;
                        }
                        #[cfg(all(feature = "native-small-gzip", not(target_arch = "wasm32")))]
                        let parsed = small_gzip.try_decode(&bytes).unwrap_or_else(|| Self::parse_response(&bytes));
                        #[cfg(not(all(feature = "native-small-gzip", not(target_arch = "wasm32"))))]
                        let parsed = Self::parse_response(&bytes);
                        match parsed {
                            Err(e) => maybe_log_error!(
                                &extra_logging,
                                "Error decoding WebSocketMessage::Binary payload",
                                Result::<(), _>::Err(e)
                            ),
                            Ok(msg) => {
                                if let Some(writer) = &mut capture {
                                    match writer.record_message(&bytes) {
                                        Ok(true) => {},
                                        Ok(false) => {
                                            log::info!("BSATN capture reached its size limit");
                                            capture = None;
                                        }
                                        Err(error) => {
                                            log::warn!("BSATN capture stopped: {error}");
                                            capture = None;
                                        }
                                    }
                                }
                                maybe_log_error!(
                                    &extra_logging,
                                    "Error sending decoded message to incoming_messages queue",
                                    incoming_messages.unbounded_send(msg)
                                )
                            },
                        }
                    }

                    Ok(Some(message)) if message.is_ping() => {
                        log::trace!("received ping");
                        idle = false;
                        record_metrics(message.as_payload().len());
                        // tokio-websockets automatically replies with a Pong.
                    },

                    Ok(Some(message)) if message.is_pong() => {
                        log::trace!("received pong");
                        idle = false;
                        want_pong = false;
                        record_metrics(message.as_payload().len());
                    },

                    Ok(Some(other)) => {
                        debug_log(&extra_logging, |file| writeln!(file, "Unexpeccted WebSocket message {other:?}"));
                        log::warn!("Unexpected WebSocket message {other:?}");
                        idle = false;
                        record_metrics(other.as_payload().len());
                    },
                },

                _ = idle_timeout_interval.tick() => {
                    if mem::replace(&mut idle, true) {
                        if want_pong {
                            // Nothing received while we were waiting for a pong.
                            debug_log(&extra_logging, |file| writeln!(file, "Connection timed out"));
                            log::warn!("Connection timed out");
                            break;
                        }

                        log::trace!("sending client ping");
                        let ping = WebSocketMessage::ping(Bytes::new());
                        if let Err(e) = self.sock.send(ping).await {
                            debug_log(&extra_logging, |file| writeln!(file, "Error sending ping: {e:?}"));
                            log::warn!("Error sending ping: {e:?}");
                            break;
                        }
                        want_pong = true;
                    }
                },

                // this is stupid. we want to handle the channel close *once*, and then disable this branch
                Some(outgoing) = async { Some(outgoing_messages.as_mut()?.next().await) } => match outgoing {
                    Some(outgoing) => {
                        let msg = Self::encode_message(outgoing);
                        if let Err(e) = self.sock.send(msg).await {
                            debug_log(&extra_logging, |file| writeln!(file, "Error sending outgoing message: {e:?}"));
                            log::warn!("Error sending outgoing message: {e:?}");
                            break;
                        }
                    }
                    None => {
                        maybe_log_error!(&extra_logging, "Error sending close frame", SinkExt::close(&mut self.sock).await);
                        outgoing_messages = None;
                    }
                },
            }
        }
        while let Some(task) = decoders.pop_front() {
            burst::deliver(task, &incoming_messages).await;
        }
    }

    #[cfg(not(feature = "browser"))]
    pub(crate) fn spawn_message_loop(
        self,
        runtime: &runtime::Handle,
        extra_logging: Option<Arc<Mutex<File>>>,
        capture: Option<crate::payload_capture::PayloadCapture>,
    ) -> (
        JoinHandle<()>,
        mpsc::UnboundedReceiver<ws::v2::ServerMessage>,
        mpsc::UnboundedSender<ws::v2::ClientMessage>,
    ) {
        let (outgoing_send, outgoing_recv) = mpsc::unbounded();
        let (incoming_send, incoming_recv) = mpsc::unbounded();
        let handle = runtime.spawn(self.message_loop(incoming_send, outgoing_recv, extra_logging, capture));
        (handle, incoming_recv, outgoing_send)
    }

    #[cfg(feature = "browser")]
    pub(crate) fn spawn_message_loop(
        self,
    ) -> (
        mpsc::UnboundedReceiver<ws::v2::ServerMessage>,
        mpsc::UnboundedSender<ws::v2::ClientMessage>,
    ) {
        let websocket_received = CLIENT_METRICS.websocket_received.with_label_values(&self.db_name);
        let websocket_received_msg_size = CLIENT_METRICS
            .websocket_received_msg_size
            .with_label_values(&self.db_name);
        let record_metrics = move |msg_size: usize| {
            websocket_received.inc();
            websocket_received_msg_size.observe(msg_size as f64);
        };

        let (outgoing_tx, outgoing_rx) = mpsc::unbounded::<ws::v2::ClientMessage>();
        let (incoming_tx, incoming_rx) = mpsc::unbounded::<ws::v2::ServerMessage>();

        let (mut ws_writer, ws_reader) = self.sock.split();

        wasm_bindgen_futures::spawn_local(async move {
            let mut incoming = ws_reader.fuse();
            let mut outgoing = outgoing_rx.fuse();

            loop {
                futures::select! {
                    // 1) inbound WS frames
                    inbound = incoming.next() => match inbound {
                        Some(Err(tokio_tungstenite_wasm::Error::ConnectionClosed)) | None => {
                            gloo_console::log!("Connection closed");
                            break;
                        },

                        Some(Ok(WebSocketMessage::Binary(bytes))) => {
                            record_metrics(bytes.len());
                            // parse + forward into `incoming_tx`
                            match Self::parse_response(&bytes) {
                                Ok(msg) => if let Err(_e) = incoming_tx.unbounded_send(msg) {
                                    gloo_console::warn!("Incoming receiver dropped.");
                                    break;
                                },
                                Err(e) => {
                                    gloo_console::warn!(
                                        "Error decoding WebSocketMessage::Binay payload: ",
                                        format!("{:?}", e)
                                    );
                                },
                            }
                        },

                        Some(Ok(WebSocketMessage::Close(r))) => {
                            let reason: String = if let Some(r) = r {
                                format!("{}:{:?}", r, r.code)
                            } else {String::default()};
                            gloo_console::warn!("Connection Closed.", reason);
                            let _ = ws_writer.close().await;
                            break;
                        },

                        Some(Err(e)) => {
                            gloo_console::warn!(
                                "Error reading message from read WebSocket stream: ",
                                format!("{:?}",e)
                            );
                            break;
                        },

                        Some(Ok(other)) => {
                            record_metrics(other.len());
                            gloo_console::warn!("Unexpected WebSocket message: ", format!("{:?}",other));
                        }
                    },

                    // 2) outbound messages
                    outbound = outgoing.next() => if let Some(client_msg) = outbound {
                        let raw = Self::encode_message(client_msg);
                        if let Err(e) = ws_writer.send(raw).await {
                            gloo_console::warn!("Error sending outgoing message:", format!("{:?}",e));
                            break;
                        }
                    } else {
                        // channel closed, so we're done  sending
                        if let Err(e) = ws_writer.close().await {
                            gloo_console::warn!("Error sending close frame:", format!("{:?}", e));
                        }
                        break;
                    },
                }
            }
        });

        (incoming_rx, outgoing_tx)
    }
}

#[cfg(test)]
mod compression_tests {
    use super::*;

    #[test]
    fn zstd_is_explicitly_negotiated_and_brotli_remains_default() {
        for (compression, expected) in [
            (ws::common::Compression::Zstd, "compression=Zstd"),
            (ws::common::Compression::default(), "compression=Brotli"),
            (ws::common::Compression::None, "compression=None"),
            (ws::common::Compression::Gzip, "compression=Gzip"),
        ] {
            let uri = make_uri_impl(
                "https://localhost".parse().unwrap(),
                "example",
                None,
                WsParams {
                    compression,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
            assert_eq!(uri.query(), Some(expected));
        }
    }
}
