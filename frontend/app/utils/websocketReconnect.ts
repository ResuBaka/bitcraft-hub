// VueUse counts attempts from one and resets the counter after every open.
// Spread out tabs reconnecting to the same API after a deployment.
export const websocketReconnect = {
  retries: -1,
  delay(attempt: number) {
    const ceiling = Math.min(15_000, 1_000 * 2 ** Math.min(attempt - 1, 4));
    return Math.round(ceiling * (0.75 + 0.25 * Math.random()));
  },
};
