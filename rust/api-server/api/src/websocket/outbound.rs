use super::OutboundWebSocketMessages;
use crate::{WEBSOCKET_CLIENT_WRITE_TIMEOUT, WebsocketEncoding};
use axum::body::Bytes;
use futures::{Sink, SinkExt};
use sockudo_ws::Message;
use std::sync::{Arc, OnceLock};
use tokio::time::{error::Elapsed, timeout};
use tokio_util::sync::CancellationToken;

const MESSAGES_SENT: &str = "websocket_outbound_messages_total";
const PAYLOAD_BYTES_SENT: &str = "websocket_outbound_payload_bytes_total";
const BURSTS_SENT: &str = "websocket_outbound_bursts_total";

pub(crate) const MAX_BURST: usize = 8;
// Stop adding frames well before sockudo's 64 KiB readiness drain. A single
// large message can cross this threshold and is always flushed immediately.
const FLUSH_AFTER_BYTES: usize = 16 * 1024;

pub(crate) fn describe_metrics() {
    metrics::describe_gauge!(
        "websocket_broadcast_queue_after_receive_messages",
        "Messages remaining in the shared broadcast queue at the last dequeue."
    );
    metrics::describe_gauge!(
        "websocket_client_queue_messages",
        "Messages queued across connected client writers at scrape time."
    );
    metrics::describe_gauge!(
        "websocket_largest_client_queue_messages",
        "Messages queued for the most backlogged connected client at scrape time."
    );
    metrics::describe_gauge!(
        "websocket_client_subscriptions",
        "Active topic memberships summed across connected clients."
    );
    metrics::describe_counter!(
        MESSAGES_SENT,
        "Application messages successfully written to client WebSockets."
    );
    metrics::describe_counter!(
        PAYLOAD_BYTES_SENT,
        "Serialized payload bytes successfully written to client WebSockets, before compression and excluding transport overhead."
    );
    metrics::describe_counter!(
        BURSTS_SENT,
        "Successful client WebSocket flushes by number of application messages."
    );
}

/// One pointer per client queue slot, including overlapping topic deliveries.
#[derive(Clone)]
pub(crate) struct QueuedMessage(Arc<SharedMessage>);

struct SharedMessage {
    message: OutboundWebSocketMessages,
    json: OnceLock<Bytes>,
    msgpack: OnceLock<Bytes>,
    protobuf: OnceLock<Bytes>,
}

impl From<OutboundWebSocketMessages> for QueuedMessage {
    fn from(message: OutboundWebSocketMessages) -> Self {
        Self(Arc::new(SharedMessage {
            message,
            json: OnceLock::new(),
            msgpack: OnceLock::new(),
            protobuf: OnceLock::new(),
        }))
    }
}

impl QueuedMessage {
    pub(crate) fn raw(&self) -> &OutboundWebSocketMessages {
        &self.0.message
    }

    // Share only the uncompressed payload. Each socket owns its deflate state.
    fn frame(&self, encoding: WebsocketEncoding) -> Message {
        match encoding {
            WebsocketEncoding::Json => {
                let bytes = self
                    .0
                    .json
                    .get_or_init(|| serde_json::to_vec(self.raw()).unwrap().into());
                Message::Text(bytes.clone())
            }
            WebsocketEncoding::Protobuf => {
                let bytes = self
                    .0
                    .protobuf
                    .get_or_init(|| super::protobuf::encode(self.raw()).into());
                Message::Binary(bytes.clone())
            }
            WebsocketEncoding::MessagePack => {
                let bytes = self
                    .0
                    .msgpack
                    .get_or_init(|| axum_codec::Codec(self.raw()).to_msgpack().unwrap().into());
                Message::Binary(bytes.clone())
            }
        }
    }

    // Drop the shared message before waiting on a possibly stalled socket.
    fn into_frame(self, encoding: WebsocketEncoding) -> (Message, &'static str) {
        (self.frame(encoding), self.raw().message_type())
    }
}

pub(crate) struct BurstWriter {
    encoding: WebsocketEncoding,
    // Register a size only on its first successful flush on this connection.
    bursts: [Option<metrics::Counter>; MAX_BURST],
    // Message types are static enum labels. Cache handles on the connection
    // so a fan-out doesn't register two labeled metrics for every frame.
    sent: Vec<(&'static str, metrics::Counter, metrics::Counter)>,
}

impl BurstWriter {
    pub(crate) fn new(encoding: WebsocketEncoding) -> Self {
        Self {
            encoding,
            bursts: Default::default(),
            sent: Vec::new(),
        }
    }

    pub(crate) async fn send<S: Sink<Message> + Unpin>(
        &mut self,
        sender: &mut S,
        first: QueuedMessage,
        rx: &kanal::AsyncReceiver<QueuedMessage>,
        stop: &CancellationToken,
    ) -> Result<Result<(), S::Error>, Elapsed> {
        let encoding = self.encoding;
        let first = first.into_frame(encoding);
        let mut pending = [("", 0); MAX_BURST];
        let mut count = 0;
        // One deadline from the first feed through the flush, including backpressure
        // during later feeds. Never wait for another message to fill the burst.
        let result = timeout(WEBSOCKET_CLIENT_WRITE_TIMEOUT, async {
            let (mut frame, mut kind) = first;
            let mut bytes = 0;
            loop {
                let len = frame.as_bytes().len();
                sender.feed(frame).await?;
                pending[count] = (kind, len);
                count += 1;
                bytes += len;
                if count == MAX_BURST || bytes >= FLUSH_AFTER_BYTES || stop.is_cancelled() {
                    break;
                }
                let Ok(Some(message)) = rx.try_recv() else {
                    break;
                };
                (frame, kind) = message.into_frame(encoding);
            }
            sender.flush().await
        })
        .await?;

        // A feed is not a write acknowledgement. On a partial failure the sink
        // cannot tell us which frames arrived; only count confirmed flushes.
        if result.is_ok() {
            self.bursts[count - 1]
                .get_or_insert_with(
                    || metrics::counter!(BURSTS_SENT, "messages" => count.to_string()),
                )
                .increment(1);
            let encoding = encoding.as_str();
            for &(message_type, payload_bytes) in &pending[..count] {
                let counters = match self
                    .sent
                    .iter()
                    .position(|(kind, _, _)| *kind == message_type)
                {
                    Some(i) => &self.sent[i],
                    None => {
                        let messages = metrics::counter!(
                            MESSAGES_SENT, "message_type" => message_type, "encoding" => encoding
                        );
                        let bytes = metrics::counter!(
                            PAYLOAD_BYTES_SENT, "message_type" => message_type, "encoding" => encoding
                        );
                        self.sent.push((message_type, messages, bytes));
                        self.sent.last().unwrap()
                    }
                };
                counters.1.increment(1);
                counters.2.increment(payload_bytes as u64);
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{FutureExt, StreamExt, channel::mpsc, future::Either, sink};
    use metrics_exporter_prometheus::PrometheusBuilder;
    use sockudo_ws::{CompressedWebSocketStream, WebSocketStream};
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io;

    #[test]
    fn client_queue_slot_is_one_pointer() {
        assert_eq!(size_of::<QueuedMessage>(), size_of::<usize>());
    }

    #[test]
    fn clones_share_lazy_wire_payloads_per_encoding() {
        let first = QueuedMessage::from(OutboundWebSocketMessages::Experience {
            experience: 100,
            level: 1,
            rank: 2,
            skill_name: "Mining".into(),
            user_id: 7,
        });
        let second = first.clone();
        assert!(first.0.json.get().is_none());
        assert!(first.0.msgpack.get().is_none());

        let json = first.frame(WebsocketEncoding::Json);
        assert!(json.is_text());
        assert_eq!(
            json.as_bytes(),
            serde_json::to_string(first.raw()).unwrap().as_bytes()
        );
        assert!(first.0.msgpack.get().is_none());
        let binary = second.frame(WebsocketEncoding::MessagePack);
        assert!(binary.is_binary());
        assert_eq!(
            binary.as_bytes(),
            axum_codec::Codec(first.raw()).to_msgpack().unwrap()
        );
        assert!(first.0.protobuf.get().is_none());
        let protobuf = first.frame(WebsocketEncoding::Protobuf);
        assert!(protobuf.is_binary());
        for (frame, other) in [
            (protobuf, second.frame(WebsocketEncoding::Protobuf)),
            (json, second.frame(WebsocketEncoding::Json)),
            (binary, first.frame(WebsocketEncoding::MessagePack)),
        ] {
            assert!(std::ptr::eq(frame.as_bytes(), other.as_bytes()));
        }
    }

    #[tokio::test]
    async fn counts_serialized_bytes_per_type_encoding_and_recipient() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let _guard = metrics::set_default_local_recorder(&recorder);
        describe_metrics();
        let (mut first, mut first_rx) = mpsc::unbounded();
        let (mut second, mut second_rx) = mpsc::unbounded();
        let message = QueuedMessage::from(OutboundWebSocketMessages::Message("café".into()));
        let reply = QueuedMessage::from(OutboundWebSocketMessages::SubscribedTopics(vec![
            "topic.123".into(),
        ]));
        let (tx, rx) = kanal::bounded_async(1);
        let stop = CancellationToken::new();

        for sender in [&mut first, &mut second] {
            assert!(tx.try_send(reply.clone()).unwrap());
            BurstWriter::new(WebsocketEncoding::Json)
                .send(sender, message.clone(), &rx, &stop)
                .await
                .unwrap()
                .unwrap();
        }
        let expected_json = r#"{"t":"Message","c":"café"}"#;
        for receiver in [&mut first_rx, &mut second_rx] {
            let Some(Message::Text(text)) = receiver.next().await else {
                panic!("expected a JSON text frame");
            };
            assert_eq!(text.as_ref(), expected_json.as_bytes());
            let Some(Message::Text(topics)) = receiver.next().await else {
                panic!("expected a subscription reply");
            };
            assert_eq!(topics, serde_json::to_vec(reply.raw()).unwrap());
        }

        BurstWriter::new(WebsocketEncoding::MessagePack)
            .send(&mut first, message.clone(), &rx, &stop)
            .await
            .unwrap()
            .unwrap();
        let Some(Message::Binary(binary)) = first_rx.next().await else {
            panic!("expected a MessagePack binary frame");
        };
        assert_eq!(
            binary.as_ref(),
            axum_codec::Codec(message.raw())
                .to_msgpack()
                .unwrap()
                .as_slice()
        );

        let rendered = recorder.handle().render();
        assert!(rendered.contains(&format!("{BURSTS_SENT}{{messages=\"2\"}} 2")));
        assert!(rendered.contains(&format!("{BURSTS_SENT}{{messages=\"1\"}} 1")));
        for (kind, encoding, count, bytes) in [
            ("Message", "json", 2, expected_json.len() * 2),
            ("Message", "messagepack", 1, binary.len()),
            (
                "SubscribedTopics",
                "json",
                2,
                serde_json::to_vec(reply.raw()).unwrap().len() * 2,
            ),
        ] {
            assert_sample(&rendered, MESSAGES_SENT, kind, encoding, count);
            assert_sample(&rendered, PAYLOAD_BYTES_SENT, kind, encoding, bytes);
        }
    }

    fn assert_sample(rendered: &str, name: &str, kind: &str, encoding: &str, value: usize) {
        assert!(
            rendered.lines().any(|line| {
                line.starts_with(&format!("{name}{{"))
                    && line.contains(&format!(r#"message_type="{kind}""#))
                    && line.contains(&format!(r#"encoding="{encoding}""#))
                    && line.ends_with(&format!("}} {value}"))
            }),
            "missing {name} for {kind}/{encoding} with value {value}:\n{rendered}"
        );
    }

    #[derive(Default)]
    struct Capture {
        bytes: Vec<u8>,
        writes: usize,
    }

    impl io::AsyncWrite for Capture {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.writes += 1;
            self.bytes.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn capped_bursts_coalesce_transport_writes_and_preserve_frames() {
        let messages: Vec<_> = (0..=MAX_BURST)
            .map(|i| {
                QueuedMessage::from(OutboundWebSocketMessages::Message(format!(
                    "frame {i} {}",
                    "test".repeat(64)
                )))
            })
            .collect();
        for encoding in [
            WebsocketEncoding::Json,
            WebsocketEncoding::MessagePack,
            WebsocketEncoding::Protobuf,
        ] {
            let compressed = encoding != WebsocketEncoding::Json;
            let (tx, rx) = kanal::bounded_async(messages.len());
            for message in &messages {
                assert!(tx.try_send(message.clone()).unwrap());
            }

            let mut capture = Capture::default();
            {
                let io = io::join(io::empty(), &mut capture);
                let server = if compressed {
                    Either::Left(CompressedWebSocketStream::server(
                        io,
                        Default::default(),
                        Default::default(),
                    ))
                } else {
                    Either::Right(WebSocketStream::server(io, Default::default()))
                };
                let (mut sender, _reader) = StreamExt::split(server);
                let stop = CancellationToken::new();
                let mut writer = BurstWriter::new(encoding);
                // The channel remains open: the final singleton must not wait for more.
                for remaining in [1, 0] {
                    let first = rx.try_recv().unwrap().unwrap();
                    writer
                        .send(&mut sender, first, &rx, &stop)
                        .now_or_never()
                        .expect("ready burst should flush in one poll")
                        .unwrap()
                        .unwrap();
                    assert_eq!(rx.len(), remaining);
                }
            }
            assert_eq!(capture.writes, 2, "compressed={compressed}");

            let io = io::join(capture.bytes.as_slice(), io::sink());
            let mut client = if compressed {
                Either::Left(CompressedWebSocketStream::client(
                    io,
                    Default::default(),
                    Default::default(),
                ))
            } else {
                Either::Right(WebSocketStream::client(io, Default::default()))
            };
            for message in &messages {
                let frame = client.next().await.unwrap().unwrap();
                assert_eq!(frame.is_binary(), compressed);
                assert_eq!(frame.as_bytes(), message.frame(encoding).as_bytes());
            }
        }
    }

    #[tokio::test]
    async fn large_payload_or_shutdown_flushes_without_taking_another_message() {
        let (tx, rx) = kanal::bounded_async(1);
        let small = QueuedMessage::from(OutboundWebSocketMessages::Message("small".into()));
        let large = OutboundWebSocketMessages::Message("x".repeat(FLUSH_AFTER_BYTES)).into();
        assert!(tx.try_send(small.clone()).unwrap());
        let stop = CancellationToken::new();
        let mut sender = sink::drain();
        let mut writer = BurstWriter::new(WebsocketEncoding::Json);
        writer
            .send(&mut sender, large, &rx, &stop)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rx.len(), 1);
        stop.cancel();
        writer
            .send(&mut sender, small, &rx, &stop)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rx.len(), 1);
    }

    #[tokio::test]
    async fn feed_and_flush_failures_only_count_previously_flushed_frames() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let _guard = metrics::set_default_local_recorder(&recorder);
        let message = QueuedMessage::from(OutboundWebSocketMessages::Message("update".into()));
        let stop = CancellationToken::new();
        let encoding = WebsocketEncoding::Json;

        // Unfold completes each item on the next feed or the final flush.
        // Fail the second item of a three- or two-frame burst respectively.
        for extra in [2, 1] {
            let (tx, rx) = kanal::bounded_async(extra);
            let mut writer = BurstWriter::new(encoding);
            let mut sender = sink::unfold(0, |n, _: Message| {
                std::future::ready(if n == 2 { Err("closed") } else { Ok(n + 1) })
            });
            writer
                .send(&mut sender, message.clone(), &rx, &stop)
                .await
                .unwrap()
                .unwrap();
            for _ in 0..extra {
                assert!(tx.try_send(message.clone()).unwrap());
            }
            assert!(matches!(
                writer.send(&mut sender, message.clone(), &rx, &stop).await,
                Ok(Err("closed"))
            ));
        }
        let rendered = recorder.handle().render();
        assert_sample(&rendered, MESSAGES_SENT, "Message", "json", 2);
        assert_sample(
            &rendered,
            PAYLOAD_BYTES_SENT,
            "Message",
            "json",
            message.frame(encoding).as_bytes().len() * 2,
        );
        assert!(rendered.contains(&format!("{BURSTS_SENT}{{messages=\"1\"}} 2")));
        assert!(!rendered.contains(&format!("{BURSTS_SENT}{{messages=\"2\"}}")));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_partial_write_bounds_refill_and_times_out_without_counting() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let _guard = metrics::set_default_local_recorder(&recorder);
        let (tx, rx) = kanal::bounded_async(crate::WEBSOCKET_CLIENT_QUEUE_CAPACITY);
        let message = QueuedMessage::from(OutboundWebSocketMessages::Message("update".into()));
        for _ in 0..MAX_BURST {
            assert!(tx.try_send(message.clone()).unwrap());
        }

        // Permit one byte onto the transport, then block the flush.
        let (io, _peer) = io::duplex(1);
        let mut sender = WebSocketStream::server(io, Default::default());
        let stop = CancellationToken::new();
        let first = rx.recv().await.unwrap();
        let start = tokio::time::Instant::now();
        let mut writer = BurstWriter::new(WebsocketEncoding::Json);
        let mut write = std::pin::pin!(writer.send(&mut sender, first, &rx, &stop));
        assert!(futures::poll!(&mut write).is_pending());
        assert!(rx.is_empty());
        for _ in MAX_BURST..2_000 {
            assert!(tx.try_send(message.clone()).unwrap());
        }
        assert!(!tx.try_send(message).unwrap());
        assert!(write.await.is_err());
        assert_eq!(start.elapsed(), WEBSOCKET_CLIENT_WRITE_TIMEOUT);
        let rendered = recorder.handle().render();
        assert!(!rendered.contains(MESSAGES_SENT));
        assert!(!rendered.contains(PAYLOAD_BYTES_SENT));
        assert!(!rendered.contains(BURSTS_SENT));
    }
}
