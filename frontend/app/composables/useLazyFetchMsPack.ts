export function useLazyFetchMsPack<ResponseT, DataT = ResponseT>(
  request: MaybeRefOrGetter<string>,
  options?: Parameters<typeof useFetchMsPack<ResponseT, DataT>>[1],
) {
  return useFetchMsPack<ResponseT, DataT>(request, { lazy: true, ...options });
}