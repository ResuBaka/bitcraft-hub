type Station = { name: string; id: string; functionTypes: number[] };

type ProjectOwner = { is_member: boolean; owner_name: string | null; owner_id: string };

const compareNames = new Intl.Collator(undefined, { sensitivity: "base", numeric: true }).compare;
const compareIds = new Intl.Collator(undefined, { numeric: true }).compare;

export function compareProjectOwners(a: ProjectOwner, b: ProjectOwner): number {
  return Number(b.is_member) - Number(a.is_member) ||
    compareNames(a.owner_name ?? a.owner_id, b.owner_name ?? b.owner_id) ||
    compareIds(a.owner_id, b.owner_id);
}

export function compareStations(a: Station, b: Station): number {
  // Missing descriptions sort last, rather than mixing them with known types.
  if (!a.functionTypes.length && b.functionTypes.length) return 1;
  if (a.functionTypes.length && !b.functionTypes.length) return -1;
  for (let i = 0; i < Math.min(a.functionTypes.length, b.functionTypes.length); i++) {
    const difference = a.functionTypes[i]! - b.functionTypes[i]!;
    if (difference) return difference;
  }
  return a.functionTypes.length - b.functionTypes.length ||
    compareNames(a.name, b.name) ||
    compareIds(a.id, b.id);
}
