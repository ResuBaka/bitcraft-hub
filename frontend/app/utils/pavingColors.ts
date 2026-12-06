// Median colors of near-opaque pixels from BitCraft's exported Unity paving
// texture arrays, with material tints and screenshot or icon references where noted.
// Keys are paving_tile_desc.id.
const DIRT_ROAD_COLOR = "#907D6C";

export const PAVING_TEXTURE_COLORS: Readonly<Partial<Record<number, string>>> = {
  1: DIRT_ROAD_COLOR,
  // Shared cobblestone array and plank texture multiplied by each Unity
  // material's tint in linear RGB, before scene lighting.
  2: "#818085",
  3: "#302F33",
  4: "#5C0F1C",
  5: "#347580",
  6: "#1F2451",
  7: "#8B5F3B",
  8: "#5C391E",
  9: "#6C3634",
  10: "#4F3063",
  11: "#34405C",
  2503202: "#8F7965",
  11103357: "#8E5952",
  16835153: "#FFA8C3",
  60301247: "#AC9868",
  103167075: "#986E62", // Red Stone Tile, Region 14 daylight reference
  132592403: "#987B62",
  198660490: "#707FA2",
  213452331: "#7E5F7E",
  267589666: "#A4A2A2",
  269008900: "#A57B60",
  288550676: DIRT_ROAD_COLOR,
  311054559: "#9F7757",
  325879543: "#A55D51",
  352145005: "#C3DEEC",
  // Fertile Ground: approximate the rendered soil rather than the raw material tint.
  353777737: "#504642",
  369582221: "#818A94",
  403273063: "#3F3731",
  409316411: "#76825D",
  422424368: "#B2AB9F",
  436455358: "#708AB1",
  463491495: "#7D5B7B",
  483411002: "#947D65",
  494759563: "#B0A89F",
  507867260: "#3F3731",
  508045254: "#708BB2",
  583235237: "#659694",
  591682601: "#A55D50",
  635428070: "#6B5F3F",
  637853479: "#524441",
  639526685: "#6B4554",
  645489484: "#845C78",
  667630599: "#8E6C65",
  771069551: "#8E6963",
  818642013: "#635D60",
  846351712: "#6B949C",
  895904764: DIRT_ROAD_COLOR,
  992254322: "#75B6C6", // Ice Pavement, daylight screenshot reference
  1006121750: "#609294",
  1016483257: "#9A7457",
  1019527158: "#659694",
  1025762388: "#4F605A",
  1029784388: "#9C884F",
  1096989728: DIRT_ROAD_COLOR,
  1097254407: "#6A7D93",
  1156311486: "#576957",
  1168892776: "#7E9284",
  1205681772: DIRT_ROAD_COLOR,
  1232353209: "#78835D",
  1255079031: "#5A9EB0", // Ice Block Pavement, daylight screenshot reference
  1273300610: "#A4854F",
  1286087168: "#CBE3EF",
  1293909898: "#997357",
  1306323800: "#604E68",
  1306682596: "#799081",
  1356317254: "#839773", // Green Stone Tile, Region 14 daylight reference
  1358495415: "#887486", // Purple Stone Tile, Region 14 daylight reference
  1354391829: "#7B8A70",
  1385118410: "#99755A",
  1402435880: "#78835D",
  1408958051: "#7890A3", // Blue Stone Tile, Region 14 daylight reference
  1438006232: "#637991",
  1490152705: "#C5D7DB",
  1494255786: "#B3B2A2", // Lavish Gilded Pavement, marble and trim averaged
  1523194747: "#39322E",
  1558761421: "#B4B8B7", // Modest Gilded Pavement
  1601962868: "#42494F",
  1609880494: "#A2814C",
  1657281810: "#769EA5",
  1666976675: "#889DA0", // Gray Stone Tile, Region 14 daylight reference
  1669917756: "#996A81",
  1673168669: "#4A5D70",
  1680911483: "#946580",
  1704798185: "#B3B5B0", // Understated Gilded Pavement
  1708022223: "#F3FAFE", // Snow, sampled Unity sprite
  1723547714: "#996A81",
  1754086208: "#AD9E6B",
  1776881252: "#B2AB9F",
  1791342264: "#A2574F",
  1811988897: "#6E999E",
  1860200338: "#524541",
  1864222703: "#738191",
  1864882908: "#C0D3D6",
  1890339316: "#798494",
  1892403282: DIRT_ROAD_COLOR,
  1893389720: "#A4775D",
  1917169512: "#C6A858", // Resplendent Gilded Pavement, gold face in daylight
  1936599632: "#9C884E",
  2002007473: "#739BA2",
  2027172497: "#6A7D93",
  2048427150: "#424144",
  2052023759: "#B3B19C", // Fancy Gilded Pavement
  2054887170: "#947D65",
  2062094708: "#796152",
  2069535728: "#A4854F",
  2073726939: "#444B54",
  2137086053: "#9F7757",
};
