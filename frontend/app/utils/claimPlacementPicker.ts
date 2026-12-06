export interface PlacementOption {
  value: string;
  label: string;
  tier?: number | null;
  color?: string;
  asset?: string;
}

// Match words independently: "red brick" should find "Brick Road (Red)".
// Keep the catalog order within each rank, including distinct IDs with the same name.
export function searchPlacements(items: PlacementOption[], search: string) {
  const query = search.trim().toLowerCase().replace(/^#/, "");
  if (!query) return items;
  const tierFilter = query.match(/\bt(?:ier)?\s*(\d+)\b/);
  const words = (tierFilter ? query.replace(tierFilter[0], "") : query).trim().split(/\s+/);
  const exact: PlacementOption[] = [],
    prefix: PlacementOption[] = [],
    matches: PlacementOption[] = [];
  for (const item of items) {
    if (tierFilter && item.tier !== Number(tierFilter[1])) continue;
    const name = item.label.toLowerCase();
    if (item.value === query || name === query) {
      exact.push(item);
    } else if (name.startsWith(query)) {
      prefix.push(item);
    } else {
      const text = `${name} #${item.value}`;
      if (words.every((word) => text.includes(word))) matches.push(item);
    }
  }
  return [...exact, ...prefix, ...matches];
}
