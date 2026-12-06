import { toRefs, useLocalStorage } from "@vueuse/core";
import type { PlanField } from "~/utils/claimPlanner";

export function useClaimPlannerSettings() {
  const saved = useLocalStorage(
    "claim-planner:settings",
    {
      showBuildings: true,
      showTerrain: false,
      showSurroundingPaving: true,
      bigHex: false,
      tilesOnly: false,
      addToSelection: false,
      pan: false,
      erase: false,
      track: false,
      tile: "1",
      field: "tile" as PlanField,
      buildingChoice: "",
      rotation: 0,
    },
    { mergeDefaults: true, writeDefaults: false },
  );
  return toRefs(saved, { replaceRef: false });
}

export function useClaimImportFields() {
  return useLocalStorage<PlanField[]>("claim-planner:import-fields", [], {
    initOnMounted: true,
    writeDefaults: false,
  });
}
