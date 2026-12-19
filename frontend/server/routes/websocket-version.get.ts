import { protobufPackage } from "../../app/generated/websocket";

// Report the deployed website's codec, even when the API rolled out first.
export default defineEventHandler((event) => {
  setResponseHeader(event, "Cache-Control", "no-store");
  const config = useRuntimeConfig(event);
  return {
    build: config.app.buildId,
    protocol: config.public.api.websocketEncoding === "Protobuf" ? protobufPackage : "MessagePack",
  };
});
