import type { ActivityMount } from "./ActivityMount";

export type PlayerActivitySnapshot = {
  player_id: string;
  region?: number;
  available: boolean;
  signed_in: boolean;
  walking: boolean | null;
  mount?: ActivityMount | null;
  server_time_ms: number | bigint;
  actions:
    | {
        action_type: string;
        successful: boolean;
        consumed: boolean;
        start_ms: number | bigint;
        duration_ms: number | bigint;
        recipe_id: number | null;
        target_id?: string | null;
        craft_id?: string | null;
        craft_owner_id?: string | null;
      }[]
    | null;
};
