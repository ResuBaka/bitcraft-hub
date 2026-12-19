import type { ClaimResponse } from "../types/ClaimResponse";

export function claimCards({ claims, total }: ClaimResponse) {
  return {
    total,
    claims: claims.map((claim) => ({
      entity_id: claim.entity_id,
      owner_player_entity_id: claim.owner_player_entity_id,
      name: claim.name,
      tier: claim.tier,
      num_tiles: claim.num_tiles,
      location: claim.location,
      region: claim.region,
      supplies: claim.supplies,
      running_upgrade: claim.running_upgrade && { description: claim.running_upgrade.description },
      stations: claim.stations,
      members: claim.members.map(({ entity_id, user_name }) => ({ entity_id, user_name })),
    })),
  };
}

export type ClaimCards = ReturnType<typeof claimCards>;