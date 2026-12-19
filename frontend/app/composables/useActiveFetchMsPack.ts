type ActiveFetchOptions<T, DataT> = Pick<
  NonNullable<Parameters<typeof useFetchMsPack<T, DataT>>[1]>,
  "deep" | "query" | "transform"
>;

/** Load a panel's data only in the browser while that panel is in use. */
export function useActiveFetchMsPack<T, DataT = T>(
  key: string,
  active: () => boolean,
  request: () => string,
  options: ActiveFetchOptions<T, DataT> = {},
) {
  const result = useFetchMsPack<T, DataT>(request, {
    ...options,
    key,
    immediate: false,
    server: false,
    watch: false,
  });
  onMounted(() => {
    if (active()) void result.execute();
  });
  watch([active, request, () => toValue(options.query)], ([isActive]) => {
    if (isActive) void result.execute();
    else result.clear();
  });
  if (import.meta.client) onScopeDispose(result.clear);
  return result;
}
