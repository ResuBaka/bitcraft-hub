// Snapshot of paving_tile_desc for the local palette comparison page.
export const PAVING_COLOR_NAMES = [
  "Gray",
  "Orange",
  "Green",
  "Blue",
  "Purple",
  "Red",
  "Yellow",
  "Teal",
  "Black",
  "White",
] as const;

export const PAVING_FAMILIES = {
  "Decorative Wood Paving": [
    2503202, 1016483257, 409316411, 1438006232, 1680911483, 1791342264, 1609880494, 1006121750,
    1523194747, 494759563,
  ],
  "Wood Paving": [
    2054887170, 311054559, 1232353209, 1097254407, 1669917756, 591682601, 1273300610, 1019527158,
    403273063, 422424368,
  ],
  "Plank Road": [
    483411002, 2137086053, 1402435880, 2027172497, 1723547714, 325879543, 2069535728, 583235237,
    507867260, 1776881252,
  ],
  "Decorative Brick Road": [
    1864222703, 1293909898, 1306682596, 436455358, 463491495, 771069551, 1936599632, 2002007473,
    1860200338, 1864882908,
  ],
  "Brick Road": [
    1890339316, 1385118410, 1168892776, 508045254, 213452331, 667630599, 1029784388, 1657281810,
    637853479, 1490152705,
  ],
  Gravel: [
    818642013, 2062094708, 1156311486, 1673168669, 1306323800, 639526685, 635428070, 1025762388,
    2048427150, 267589666,
  ],
  Cobblestone: [
    369582221, 1893389720, 1354391829, 198660490, 645489484, 11103357, 60301247, 846351712,
    1601962868, 352145005,
  ],
  "Stone Tile": [
    1666976675, 269008900, 1356317254, 1408958051, 1358495415, 103167075, 1754086208, 1811988897,
    2073726939, 1286087168,
  ],
} as const;

export const OTHER_PAVING_GROUPS = {
  "Legacy roads": [
    [1, "Dirt Road", 1],
    [2, "Gray Cobblestone Road", 1],
    [3, "Black Cobblestone Road", 1],
    [4, "Red Cobblestone Road", 1],
    [5, "Teal Cobblestone Road", 1],
    [6, "Blue Cobblestone Road", 1],
    [7, "Planked Road", 1],
    [8, "Dark Planked Road", 1],
    [9, "Red Planked Road", 1],
    [10, "Purple Planked Road", 1],
    [11, "Blue Planked Road", 1],
    [288550676, "Dirt Road", 1],
    [895904764, "Dirt Road", 1],
    [1096989728, "Dirt Road", 1],
    [1205681772, "Dirt Road", 1],
    [1892403282, "Dirt Road", 1],
  ],
  "Special paving": [
    [353777737, "Fertile Ground", 1],
    [132592403, "Hay Paving", -1],
    [16835153, "Blossom Pavement", 1],
    [992254322, "Ice Pavement", 2],
    [1255079031, "Ice Block Pavement", 2],
    [1708022223, "Snow", 2],
    [1900705292, "TownRuinsPavingA", 1],
    [997205906, "TownRuinsPavingB", 1],
    [691162837, "TownRuinsPavingC", 1],
    [1558761421, "Modest Gilded Pavement", 1],
    [1704798185, "Understated Gilded Pavement", 1],
    [2052023759, "Fancy Gilded Pavement", 1],
    [1494255786, "Lavish Gilded Pavement", 1],
    [1917169512, "Resplendent Gilded Pavement", 1],
  ],
  "Confetti paving": [
    [1913042228, "Black Confetti Pavement", -1],
    [1310882003, "Blue Confetti Pavement", -1],
    [224451911, "Gold Confetti Pavement", -1],
    [1393098964, "Green Confetti Pavement", -1],
    [1662187626, "Orange Confetti Pavement", -1],
    [891906577, "Pink Confetti Pavement", -1],
    [621824886, "Purple Confetti Pavement", -1],
    [143244785, "Red Confetti Pavement", -1],
    [491871780, "White Confetti Pavement", -1],
    [551642903, "Yellow Confetti Pavement", -1],
  ],
} as const;

export const PAVING_TILE_DETAILS = new Map<number, { name: string; tier: number }>();
for (const [family, ids] of Object.entries(PAVING_FAMILIES)) {
  ids.forEach((id, index) => {
    PAVING_TILE_DETAILS.set(id, {
      name: `${family} (${PAVING_COLOR_NAMES[index]})`,
      tier: index + 1,
    });
  });
}
for (const group of Object.values(OTHER_PAVING_GROUPS)) {
  for (const [id, name, tier] of group) PAVING_TILE_DETAILS.set(id, { name, tier });
}
