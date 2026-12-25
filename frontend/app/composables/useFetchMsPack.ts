import { unpack } from "msgpackr/unpack";
import type { UseFetchOptions } from "nuxt/app";

const nil = new Uint8Array([0xc0]);

export function decodeMsPack<T>(buffer: ArrayBuffer): T {
  try {
    return unpack(new Uint8Array(buffer));
  } catch (cause) {
    throw new Error("Failed to parse msgpack response.", { cause });
  } finally {
    // msgpackr keeps its last DataView even after clearSource(). Avoid pinning a
    // multi-MB catalog until the next request, without detaching binary fields.
    if (buffer.byteLength >= 256 * 1024) unpack(nil);
  }
}

export function useFetchMsPack<ResponseT, DataT = ResponseT>(
  request: MaybeRefOrGetter<string>,
  options?: Omit<UseFetchOptions<ResponseT, DataT>, "middleware">,
) {
  const config = useRuntimeConfig();
  const fetchOptions: UseFetchOptions<ArrayBuffer, DataT> = {
    // Keep Nuxt's payload key identical during SSR and client hydration.
    baseURL: config.public.api.base,
    timeout: 5000,
    ...options,
    async onRequest(context) {
      if (import.meta.server && config.apiBase && !options?.baseURL) {
        context.options.baseURL = config.apiBase;
      }
      const hooks = options?.onRequest;
      for (const hook of Array.isArray(hooks) ? hooks : hooks ? [hooks] : []) {
        await hook(context);
      }
    },
    headers: { Accept: "application/vnd.msgpack" },
    responseType: "arrayBuffer",
    transform(response) {
      const decoded = decodeMsPack<ResponseT>(response);
      return options?.transform ? options.transform(decoded) : (decoded as unknown as DataT);
    },
  };
  return useFetch(request, fetchOptions);
}
