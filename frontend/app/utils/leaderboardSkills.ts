export const leaderboardIcons: Record<string, { icon: string; class: string }> = {
  Fishing: { icon: "i-mdi-fish", class: "text-blue-500" },
  Mining: { icon: "i-mdi-pickaxe", class: "text-gray-500" },
  Woodcutting: { icon: "i-mdi-forest", class: "text-emerald-600" },
  Farming: { icon: "i-mdi-sprout", class: "text-emerald-600" },
  Carpentry: { icon: "i-mdi-hand-saw", class: "text-amber-700" },
  Foraging: { icon: "i-mdi-leaf", class: "text-emerald-600" },
  Forestry: { icon: "i-mdi-axe", class: "text-amber-700" },
  Masonry: { icon: "i-mdi-screwdriver", class: "text-gray-500" },
  Smithing: { icon: "i-mdi-anvil", class: "text-gray-500" },
  Scholar: { icon: "i-mdi-school", class: "text-sky-600" },
  Hunting: { icon: "i-mdi-bow-arrow", class: "text-slate-600" },
  Cooking: { icon: "i-mdi-stove", class: "text-orange-600" },
  Leatherworking: { icon: "i-mdi-bag-personal", class: "text-amber-700" },
  Tailoring: { icon: "i-mdi-tshirt-crew", class: "text-indigo-600" },
  Sailing: { icon: "i-mdi-sail-boat", class: "text-sky-600" },
  Slayer: { icon: "i-mdi-sword", class: "text-rose-600" },
  Taming: { icon: "i-mdi-paw", class: "text-amber-600" },
  Construction: { icon: "i-mdi-hard-hat", class: "text-yellow-600" },
  "Time Online": { icon: "i-mdi-timer-outline", class: "text-cyan-600" },
  "Time Played": { icon: "i-mdi-clock-outline", class: "text-cyan-600" },
  Experience: { icon: "i-mdi-star-circle", class: "text-amber-500" },
  Level: { icon: "i-mdi-chart-line", class: "text-emerald-600" },
};

export function formatLeaderboardTime(seconds: number) {
  const units = [Math.floor(seconds / 86400), Math.floor(seconds / 3600) % 24, Math.floor(seconds / 60) % 60, Math.floor(seconds) % 60];
  return units.map((n, i) => n ? n + "dhms"[i]! : "").filter(Boolean).join(" ");
}
