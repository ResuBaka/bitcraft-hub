<script setup lang="ts">
import { compareSkillNames } from "~/utils/skillOrder";
import { leaderboardIcons as icons } from "~/utils/leaderboardSkills";
import type { RankType } from "~/types/RankType";
import type { GetTop100Response } from "~/types/GetTop100Response";

const props = defineProps<{
  claimId: number | bigint;
}>();

const { data: leaderboard, pending } = await useFetchMsPack<GetTop100Response>(
  () => {
    return `/api/bitcraft/leaderboard/claims/${props["claimId"]}`;
  },
  {
    lazy: true,
    pick: ["leaderboard"],
  },
);

const skills = computed(() => {
  if (!leaderboard.value?.leaderboard) {
    return [];
  }

  return Object.keys(leaderboard.value.leaderboard).filter((name) => {
    return name !== "Experience" && name !== "Level";
  }).sort(compareSkillNames);
});

const selectedSkills = ref("Experience");

const skillMenu = computed(() => {
  const menu = [
    { value: "Experience", label: "Total experience" },
    { value: "Level", label: "Total level" },
  ];

  for (const skill of skills.value) {
    menu.push({ value: skill, label: skill });
  }

  return menu.map((item) => ({
    ...item,
    icon: icons[item.value]?.icon,
  }));
});

const topics = computed(() => {
  const topicsSet = new Set<string>();

  if (!leaderboard.value?.leaderboard?.[selectedSkills.value]) {
    return [];
  }

  for (const player of leaderboard.value.leaderboard[selectedSkills.value] ?? []) {
    if (!player) {
      continue;
    }

    topicsSet.add(`experience:${selectedSkills.value}.${player.player_id.toString()}`);
  }

  return Array.from(topicsSet);
});

const totalExperienceTopics = computed(() => {
  const topicsSet = new Set<string>();

  if (!leaderboard.value?.leaderboard?.Experience) {
    return [];
  }

  for (const player of leaderboard.value.leaderboard.Experience) {
    if (!player) {
      continue;
    }

    topicsSet.add(`total_experience.${player.player_id.toString()}`);
  }

  return Array.from(topicsSet);
});

const toBigInt = (value: number | bigint | undefined) => {
  if (typeof value === "bigint") {
    return value;
  }

  if (typeof value === "number") {
    return BigInt(Math.trunc(value));
  }

  return 0n;
};

const reorderByExperience = (list: RankType[], startIndex: number) => {
  if (startIndex < 0 || startIndex >= list.length) {
    return;
  }

  const xp = (row: RankType) => "experience" in row ? toBigInt(row.experience) : 0n;
  let index = startIndex;

  while (index > 0) {
    const current = xp(list[index]!);
    const prev = xp(list[index - 1]!);

    if (current <= prev) {
      break;
    }

    const temp = list[index - 1]!;
    list[index - 1] = list[index]!;
    list[index] = temp;
    index -= 1;
  }

  while (index < list.length - 1) {
    const current = xp(list[index]!);
    const next = xp(list[index + 1]!);

    if (current >= next) {
      break;
    }

    const temp = list[index + 1]!;
    list[index + 1] = list[index]!;
    list[index] = temp;
    index += 1;
  }
};

registerWebsocketMessageHandler("Experience", topics, (message) => {
  const board = leaderboard.value;
  const list = board?.leaderboard[message.skill_name]?.filter((entry) => "experience" in entry && "level" in entry);

  if (!board || !list) {
    return;
  }

  const index = list.findIndex((item) => String(item.player_id) === String(message.user_id));
  const previous = list[index];
  if (!previous) {
    return;
  }

  list[index] = { ...previous, experience: Number(message.experience), level: Number(message.level) };
  reorderByExperience(list, index);
  board.leaderboard[message.skill_name] = list;
  triggerRef(leaderboard);
});

registerWebsocketMessageHandler("TotalExperience", totalExperienceTopics, (message) => {
  const board = leaderboard.value;
  const list = board?.leaderboard.Experience?.slice();

  if (!board || !list) {
    return;
  }

  const index = list.findIndex((item) => String(item.player_id) === String(message.user_id));
  if (index === -1) {
    return;
  }

  const previous = list[index];
  if (!previous || !("experience_per_hour" in previous)) return;
  list[index] = { ...previous, experience: message.experience };
  reorderByExperience(list, index);
  board.leaderboard.Experience = list;
  triggerRef(leaderboard);
});

</script>

<template>
  <UContainer class="py-6">
    <div class="flex flex-col gap-4">
      <h2 class="text-xl font-semibold tracking-tight text-center">Claim Leaderboard</h2>

      <USelectMenu
        v-model="selectedSkills"
        class="lg:hidden"
        value-key="value"
        label-key="label"
        :items="skillMenu"
      />

      <div class="hidden lg:grid lg:grid-cols-5 gap-2">
        <UButton
          v-for="skill in skillMenu"
          :key="skill.value"
          :variant="selectedSkills === skill.value ? 'solid' : 'soft'"
          color="neutral"
          @click="selectedSkills = skill.value"
        >
          <template #leading>
            <UIcon
              v-if="skill.icon"
              :name="skill.icon"
              :class="icons[skill.value]?.class || 'text-gray-500'"
            />
          </template>
          {{ skill.label }}
        </UButton>
      </div>

      <div class="rounded-lg border border-gray-200 shadow-sm dark:border-gray-800">
        <div class="w-full overflow-x-auto">
          <BitcraftLeaderboardTable
            :key="selectedSkills"
            :skill="selectedSkills"
            :rows="leaderboard?.leaderboard?.[selectedSkills] ?? []"
            :loading="pending"
          />
        </div>
      </div>
    </div>
  </UContainer>
</template>
