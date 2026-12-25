import { useDocumentVisibility, useTimeoutPoll, useWebSocket } from "@vueuse/core";
import { unpack } from "msgpackr/unpack";
import type { WebSocketHandlerMessage, WebSocketMessageHandlers } from "~/types";
import type { RegionStatus } from "~/types/RegionStatus";
import type { InboundWebSocketMessages } from "~/types/InboundWebSocketMessages";
import type { OutboundWebSocketMessages } from "~/types/OutboundWebSocketMessages";
import { claimWebsocketReload } from "~/utils/websocketVersion";
import { websocketReconnect } from "~/utils/websocketReconnect";
import { WebsocketTopicRegistry } from "~/utils/websocketTopicRegistry";

export const useWebsocketStore = defineStore("websocket", () => {
  const configStore = useConfigStore();
  const sharedTrackingEnabled = ref(false);
  const websocket_message_event_handler: WebSocketMessageHandlers = {};
  const topics_currently_subscribed: Ref<string[]> = ref([]);
  const topicRegistry = new WebsocketTopicRegistry();

  const readOnlyTopicsCurrentlySubscribed = computed(() => topics_currently_subscribed.value);

  const {
    app,
    public: { api },
  } = useRuntimeConfig();

  const regionStatus = shallowRef<RegionStatus>({ disconnected: [], syncing: [] });
  const receivingStatus = ref(false);
  const visibility = useDocumentVisibility();
  // Live updates are opt-in. Keep the warning available to read-only visitors,
  // and never let a slow HTTP response override a newer socket transition.
  const statusPoll = useTimeoutPoll(async () => {
    const previous = regionStatus.value;
    try {
      const current = await $fetch<RegionStatus>("/api/bitcraft/region-status", {
        baseURL: api.base,
        timeout: 5000,
        retry: 0,
        cache: "no-store",
      });
      if (
        !receivingStatus.value &&
        previous === regionStatus.value &&
        Array.isArray(current.disconnected) &&
        Array.isArray(current.syncing)
      ) {
        regionStatus.value = current;
      }
    } catch {
      // A failed request tells us nothing about the upstream regions.
    }
  }, 30_000, { immediate: false, immediateCallback: true });

  const messagePackUrl = `${api.websocket}/websocket?encoding=MessagePack`;
  const socketUrl = ref(messagePackUrl);
  let codec: typeof import("../utils/websocketProtobuf") | undefined;
  let opening = 0;
  // Undefined: normal operation. Null: stale codec chunk, any new build works.
  let requiredProtocol: string | null | undefined;

  // API and website deployments can finish in either order. Only mismatched
  // tabs check for a compatible website; keep live updates going in the meantime.
  const updates = useTimeoutPoll(async () => {
    try {
      const latest = await $fetch("/websocket-version", {
        baseURL: app.baseURL,
        cache: "no-store",
        timeout: 5000,
        retry: 0,
      });
      if (!updates.isActive.value || requiredProtocol === undefined) return;
      if (claimWebsocketReload(latest, app.buildId, requiredProtocol, sessionStorage)) {
        reloadNuxtApp();
      }
    } catch {
      // The website may be restarting. Retry on the next poll.
    }
  }, 60_000, { immediate: false, immediateCallback: true });

  const { send, status, ws: currentSocket, close: disconnect, open: connect } = useWebSocket(
    socketUrl,
    {
      autoConnect: false,
      onDisconnected(socket, event) {
        if (socket !== currentSocket.value) return;
        receivingStatus.value = false;
        if (!codec || event.code !== 4001) return;
        useFallback(event.reason);
      },
      onMessage: handleMessage,
      autoReconnect: websocketReconnect,
      immediate: false,
      onConnected: (ws) => {
        // Decode binary frames synchronously so ordered deltas stay ordered.
        ws.binaryType = "arraybuffer";
        sendMessage({ t: "Subscribe", c: { topics: topics_currently_subscribed.value } });
        sendMessage({ t: "ListSubscribedTopics" });
      },
    },
  );

  function useFallback(protocol: string | null) {
    requiredProtocol = protocol;
    codec = undefined;
    socketUrl.value = messagePackUrl;
    connect();
    updates.resume();
  }

  // Load the optional codec before opening so commands and ordered deltas
  // are always processed synchronously, including after a reconnect.
  async function open() {
    const attempt = ++opening;
    if (import.meta.client && api.websocketEncoding === "Protobuf" && !codec) {
      try {
        const loaded = await import("../utils/websocketProtobuf");
        if (attempt !== opening) return;
        codec = loaded;
        socketUrl.value = `${api.websocket}/websocket?encoding=Protobuf&protocol=${codec.protobufPackage}`;
      } catch {
        // A tab can enable live updates after its original chunk was retired.
        if (attempt === opening) useFallback(null);
        return;
      }
    }
    connect();
  }

  function close(code?: number, reason?: string) {
    opening++;
    updates.pause();
    requiredProtocol = undefined;
    receivingStatus.value = false;
    disconnect(code, reason);
  }

  onScopeDispose(() => {
    opening++;
  });

  subscribe(
    "RegionStatus",
    "region_status",
    (snapshot) => {
      if (!snapshot) return;
      receivingStatus.value = true;
      regionStatus.value = snapshot;
    },
    "region-status",
    true,
  );

  onMounted(() => {
    watch([receivingStatus, visibility], ([live, visible]) => {
      if (!live && visible === "visible") statusPoll.resume();
      else statusPoll.pause();
    }, { immediate: true });
    watch(
      () => configStore.websocket.enabled_default || sharedTrackingEnabled.value,
      (enabled) => {
        if (enabled) {
          open();
        } else {
          close();
        }
      },
      { immediate: true },
    );
  });

  function handleMessage(_ws: WebSocket, event: MessageEvent) {
    let message: OutboundWebSocketMessages | undefined;
    if (codec) {
      if (!(event.data instanceof ArrayBuffer)) return;
      message = codec.decodeEvent(event.data);
      if (!message) return;
    } else if (typeof event.data === "string") {
      if (event.data.startsWith("{")) {
        message = JSON.parse(event.data);
      } else if (event.data.startsWith("t: ")) {
        console.warn("yaml", event.data);
      } else if (event.data.startsWith("t =")) {
        console.warn("toml", event.data);
      }
    } else if (event.data instanceof ArrayBuffer) {
      message = unpack(event.data, {
        // @ts-expect-error
        int64AsType: "auto",
      });
    }

    if (!message) {
      console.warn("no message");
      return;
    }

    const eventType = message.t;
    const messageHandler = websocket_message_event_handler[eventType] as
      | Map<string, (message: WebSocketHandlerMessage<typeof eventType>) => void>
      | undefined;

    if (messageHandler) {
      for (const handler of messageHandler.values()) {
        if ("c" in message) {
          handler(message.c as WebSocketHandlerMessage<typeof eventType>);
        } else {
          handler(undefined as WebSocketHandlerMessage<typeof eventType>);
        }
      }
    } else {
      if (import.meta.env.DEV) {
        console.warn(`No handler found for message type ${eventType}`);
      }
    }
  }

  function sendMessage(message: InboundWebSocketMessages) {
    if (status.value !== "OPEN") {
      return;
    }

    send(codec ? codec.encodeCommand(message) : JSON.stringify(message));
  }

  function subscribe<T extends OutboundWebSocketMessages["t"]>(
    eventType: T,
    topic: MaybeRefOrGetter<string | string[]>,
    handler: (message: WebSocketHandlerMessage<T>) => void,
    instanceId: string,
    lazy: boolean = false,
  ) {
    const unwrapped = toValue(topic);
    const newTopics = topicRegistry.add(
      `${eventType}:${instanceId}`,
      typeof unwrapped === "string" ? [unwrapped] : unwrapped,
    );
    topics_currently_subscribed.value.push(...newTopics);

    if (!websocket_message_event_handler[eventType]) {
      websocket_message_event_handler[eventType] = new Map();
      if (!lazy && newTopics.length > 0) {
        sendMessage({ t: "Subscribe", c: { topics: newTopics } });
      }
      websocket_message_event_handler[eventType].set(instanceId, handler);
    } else {
      if (!lazy && newTopics.length > 0) {
        sendMessage({ t: "Subscribe", c: { topics: newTopics } });
      }
      websocket_message_event_handler[eventType].set(instanceId, handler);
    }
  }

  function subscribeTopicsOnly(topic: MaybeRefOrGetter<string | string[]>, lazy: boolean = false) {
    const unwrapped = toValue(topic);
    const newTopics = topicRegistry.addPermanent(
      typeof unwrapped === "string" ? [unwrapped] : unwrapped,
    );
    topics_currently_subscribed.value.push(...newTopics);

    if (!lazy && newTopics.length > 0) {
      sendMessage({ t: "Subscribe", c: { topics: newTopics } });
    }
  }

  function unsubscribe<T extends OutboundWebSocketMessages["t"]>(
    eventType: T,
    topic: string | null,
    instanceId: string,
  ) {
    const owner = `${eventType}:${instanceId}`;
    const { released, hasOwner } = topic === null
      ? { released: topicRegistry.removeOwner(owner), hasOwner: false }
      : topicRegistry.remove(owner, [topic]);

    if (!hasOwner && websocket_message_event_handler[eventType]) {
      websocket_message_event_handler[eventType].delete(instanceId);
      if (websocket_message_event_handler[eventType].size === 0) {
        delete websocket_message_event_handler[eventType];
      }
    }

    for (const topic of released) {
      sendMessage({ t: "Unsubscribe", c: { topic: topic } });
      if (topics_currently_subscribed.value.includes(topic)) {
        topics_currently_subscribed.value.splice(
          topics_currently_subscribed.value.indexOf(topic),
          1,
        );
      }
    }
  }

  return {
    sharedTrackingEnabled,
    regionStatus,
    subscribedTopics: readOnlyTopicsCurrentlySubscribed,
    subscribeTopicsOnly,
    subscribe,
    unsubscribe,
    sendMessage,
    open,
    status,
    close,
    isConnected: computed(() => status.value === "OPEN"),
  };
});
