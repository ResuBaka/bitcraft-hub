export default defineAppConfig({
  ui: {
    colors: {
      neutral: "neutral",
    },
    card: {
      variants: {
        variant: {
          outline: { root: "grain-surface" },
          solid: { root: "grain-surface" },
        },
      },
      defaultVariants: {
        variant: "soft",
      },
    },
    slideover: {
      slots: { content: "grain-surface" },
    },
  },
});
