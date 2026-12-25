// The header and the command palette share the same page names and destinations.
export const navigationItems = [
  { label: "Leaderboards", to: "/", icon: "i-lucide-trophy", keywords: "home rankings xp" },
  { label: "Items", to: "/items", icon: "i-lucide-box", keywords: "cargo recipes crafting" },
  { label: "Claims", to: "/claims", icon: "i-lucide-flag", keywords: "settlements" },
  { label: "Map", to: "/map", icon: "i-lucide-map", keywords: "world atlas" },
  { label: "Empires", to: "/empires", icon: "i-lucide-crown", keywords: "capitals" },
  { label: "Players", to: "/players", icon: "i-lucide-users", keywords: "characters" },
  { label: "Market", to: "/market", icon: "i-lucide-store", keywords: "marketplace orders prices trade" },
  { label: "Buildings", to: "/buildings", icon: "i-lucide-building-2", keywords: "stations" },
  {
    label: "Tools",
    to: "/tools",
    icon: "i-lucide-wrench",
    children: [
      { label: "Account Overview", to: "/tools/account-overview", icon: "i-lucide-layout-dashboard", keywords: "dashboard monitor alerts" },
      { label: "Claim Planner", to: "/tools/claim-planner", icon: "i-lucide-hexagon", keywords: "plan tiles" },
      { label: "Equipment Reroll Planner", to: "/tools/reroll-planner", icon: "i-lucide-dices", keywords: "gear recraft basket" },
    ],
  },
];
