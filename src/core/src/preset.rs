//! Battery presets: the packs DroidPowerSense supports, and their discharge curves.
//!
//! The user picks a preset in Amidala; the board stores its id in `BATT_PRESET`
//! (firmware-design.md, *Battery presets*). Voltages here are rest (open-circuit) voltages, per
//! cell; a pack's values are the cell values times its cell count. All are starting points to
//! refine from bench discharges.

/// Cell chemistry. The discriminant is the `chemistry` code in `GetBatteryPreset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chemistry {
    LiIon = 1,
    LiPo = 2,
    LiFePo4 = 3,
}

/// One point on a discharge curve: rest voltage per cell and state of charge in permille.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CurvePoint {
    pub cell_mv: u16,
    pub permille: u16,
}

const fn p(cell_mv: u16, permille: u16) -> CurvePoint {
    CurvePoint { cell_mv, permille }
}

/// Li-ion and LiPo, 5 % and up: the Snips Controllers curve (SnipsControllers src/battery.cpp)
/// with its 50 mV load offset added back, so these are rest voltages. 100 % starts at 4.10 V, as
/// Snips chose, so a freshly charged pack shows full. Highest voltage first. The 0 % point is the
/// chemistry's empty voltage, appended per chemistry.
const LITHIUM_POINTS: [CurvePoint; 18] = [
    p(4_100, 1_000),
    p(4_060, 900),
    p(4_020, 800),
    p(3_980, 750),
    p(3_950, 700),
    p(3_910, 650),
    p(3_870, 600),
    p(3_850, 550),
    p(3_840, 500),
    p(3_820, 450),
    p(3_800, 400),
    p(3_790, 350),
    p(3_770, 300),
    p(3_750, 250),
    p(3_730, 200),
    p(3_710, 150),
    p(3_690, 100),
    p(3_610, 50),
];

const LIION_CURVE: [CurvePoint; 19] = with_empty(LITHIUM_POINTS, 3_200);
const LIPO_CURVE: [CurvePoint; 19] = with_empty(LITHIUM_POINTS, 3_300);

/// LiFePO4 rest curve. Flat from about 20 % to 80 %, so a percent from voltage is coarse there
/// and a capacity (coulomb counting) matters for these packs.
const LIFEPO4_CURVE: [CurvePoint; 11] = [
    p(3_400, 1_000),
    p(3_350, 900),
    p(3_320, 800),
    p(3_300, 700),
    p(3_270, 600),
    p(3_260, 500),
    p(3_250, 400),
    p(3_220, 300),
    p(3_200, 200),
    p(3_000, 100),
    p(2_900, 0),
];

const fn with_empty(points: [CurvePoint; 18], empty_mv: u16) -> [CurvePoint; 19] {
    let mut out = [p(empty_mv, 0); 19];
    let mut i = 0;
    while i < 18 {
        out[i] = points[i];
        i += 1;
    }
    out
}

impl Chemistry {
    /// Discharge curve, highest voltage first, ending at 0 %.
    pub fn curve(self) -> &'static [CurvePoint] {
        match self {
            Chemistry::LiIon => &LIION_CURVE,
            Chemistry::LiPo => &LIPO_CURVE,
            Chemistry::LiFePo4 => &LIFEPO4_CURVE,
        }
    }

    /// Rest voltage per cell where the curve reaches 100 %.
    pub fn full_cell_mv(self) -> u16 {
        self.curve()[0].cell_mv
    }

    /// Rest voltage per cell at 0 %: just above where a tool pack's own protection cuts out.
    pub fn empty_cell_mv(self) -> u16 {
        self.curve()[self.curve().len() - 1].cell_mv
    }

    /// Hard floor on the raw voltage under load, per cell (firmware-design.md, *Low battery*).
    pub fn load_floor_cell_mv(self) -> u16 {
        match self {
            Chemistry::LiIon => 2_900,
            Chemistry::LiPo => 3_100,
            Chemistry::LiFePo4 => 2_600,
        }
    }

    /// Default internal resistance per cell, in milliohms, before the board learns the pack's.
    pub fn default_cell_resistance_mohm(self) -> u32 {
        match self {
            Chemistry::LiIon => 20,
            Chemistry::LiPo => 5,
            Chemistry::LiFePo4 => 10,
        }
    }

    /// Whether the board learns this chemistry's capacity with `BATT_CAPACITY_MAH` = 0
    /// (firmware-design.md, *Battery level*). Not LiFePO4: its curve is too flat between about
    /// 20 % and 80 % for a voltage percent to measure a 20 % drop.
    pub fn learns_capacity(self) -> bool {
        !matches!(self, Chemistry::LiFePo4)
    }

    /// Name used in `GetBatteryPreset` and on serial.
    pub fn name(self) -> &'static str {
        match self {
            Chemistry::LiIon => "LIION",
            Chemistry::LiPo => "LIPO",
            Chemistry::LiFePo4 => "LIFEPO4",
        }
    }
}

/// Resistance between the pack and the INA237's VBUS that isn't in the pack: battery lead, XT60,
/// FETs and shunt. Added to the pack resistance for the default sag correction.
pub const PATH_RESISTANCE_MOHM: u32 = 10;

/// A battery the user can select.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset {
    /// `BATT_PRESET` value. 0 is reserved for "unconfigured".
    pub id: u8,
    /// Sent in BatteryInfo `model_name` (under 32 bytes) and on serial (no commas).
    pub name: &'static str,
    pub chemistry: Chemistry,
    pub cells: u8,
}

/// Every selectable preset, in catalog order (`GetBatteryPreset` index).
pub const PRESETS: [Preset; 5] = [
    Preset {
        id: 1,
        name: "18V/20V Max tool pack",
        chemistry: Chemistry::LiIon,
        cells: 5,
    },
    Preset {
        id: 2,
        name: "FLEX 24V tool pack",
        chemistry: Chemistry::LiIon,
        cells: 6,
    },
    Preset {
        id: 3,
        name: "6S LiPo",
        chemistry: Chemistry::LiPo,
        cells: 6,
    },
    Preset {
        id: 4,
        name: "7S Li-ion 24V",
        chemistry: Chemistry::LiIon,
        cells: 7,
    },
    Preset {
        id: 5,
        name: "8S LiFePO4 24V",
        chemistry: Chemistry::LiFePo4,
        cells: 8,
    },
];

/// The load floor an unconfigured board uses: the lowest preset's (5S Li-ion, 14.5 V). The cell
/// count is unknown, so this only stops a deep discharge; on a 6S–8S pack it comes late. Below
/// every preset's floor, so it never cuts off a pack that's within its own limits.
pub const UNCONFIGURED_LOAD_FLOOR_MV: u32 = 14_500;

/// The preset with this `BATT_PRESET` id, or `None` for 0 (unconfigured) or an unknown id.
pub fn by_id(id: u8) -> Option<&'static Preset> {
    PRESETS.iter().find(|preset| preset.id == id)
}

impl Preset {
    pub fn full_mv(&self) -> u32 {
        self.chemistry.full_cell_mv() as u32 * self.cells as u32
    }

    pub fn empty_mv(&self) -> u32 {
        self.chemistry.empty_cell_mv() as u32 * self.cells as u32
    }

    pub fn load_floor_mv(&self) -> u32 {
        self.chemistry.load_floor_cell_mv() as u32 * self.cells as u32
    }

    /// Default resistance from the pack's rest voltage to VBUS: cells plus the board path.
    pub fn default_resistance_mohm(&self) -> u32 {
        self.chemistry.default_cell_resistance_mohm() * self.cells as u32 + PATH_RESISTANCE_MOHM
    }

    /// State of charge in permille for a pack rest voltage: linear between curve points, clamped
    /// to 0–1000.
    pub fn permille_for_rest_mv(&self, pack_mv: u32) -> u16 {
        let curve = self.chemistry.curve();
        let cells = self.cells as u32;
        let at = |i: usize| curve[i].cell_mv as u32 * cells;

        if pack_mv >= at(0) {
            return curve[0].permille;
        }
        let last = curve.len() - 1;
        if pack_mv <= at(last) {
            return curve[last].permille;
        }
        for i in 1..curve.len() {
            let (upper_mv, lower_mv) = (at(i - 1), at(i));
            if pack_mv >= lower_mv {
                let (upper, lower) = (curve[i - 1].permille as u32, curve[i].permille as u32);
                let span_mv = upper_mv - lower_mv;
                // Round to the nearest permille.
                let above = (pack_mv - lower_mv) * (upper - lower);
                return (lower + (above + span_mv / 2) / span_mv) as u16;
            }
        }
        curve[last].permille // unreachable: the bottom clamp above catches it
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_nonzero() {
        for (i, a) in PRESETS.iter().enumerate() {
            assert_ne!(a.id, 0);
            for b in &PRESETS[i + 1..] {
                assert_ne!(a.id, b.id);
            }
        }
    }

    #[test]
    fn names_fit_model_name_and_serial() {
        for preset in &PRESETS {
            assert!(preset.name.len() < 32, "{}", preset.name);
            assert!(!preset.name.contains(','), "{}", preset.name);
            assert!(preset.name.is_ascii());
        }
    }

    #[test]
    fn unconfigured_and_unknown_ids_have_no_preset() {
        assert_eq!(by_id(0), None);
        assert_eq!(by_id(6), None);
        assert_eq!(by_id(2).unwrap().name, "FLEX 24V tool pack");
    }

    #[test]
    fn curves_descend_from_full_to_empty() {
        for chemistry in [Chemistry::LiIon, Chemistry::LiPo, Chemistry::LiFePo4] {
            let curve = chemistry.curve();
            assert_eq!(curve[0].permille, 1_000);
            assert_eq!(curve[curve.len() - 1].permille, 0);
            for pair in curve.windows(2) {
                assert!(pair[0].cell_mv > pair[1].cell_mv, "{chemistry:?}");
                assert!(pair[0].permille > pair[1].permille, "{chemistry:?}");
            }
            assert!(chemistry.load_floor_cell_mv() < chemistry.empty_cell_mv());
        }
    }

    #[test]
    fn unconfigured_floor_is_the_lowest_preset_floor() {
        let lowest = PRESETS.iter().map(Preset::load_floor_mv).min().unwrap();
        assert_eq!(UNCONFIGURED_LOAD_FLOOR_MV, lowest);
    }

    #[test]
    fn every_preset_fits_the_board() {
        // Board rating 32 V; the LM5060 UVLO is about 7.5 V.
        for preset in &PRESETS {
            assert!(preset.chemistry.full_cell_mv() as u32 * preset.cells as u32 <= 32_000);
            assert!(preset.load_floor_mv() > 7_500);
        }
    }

    #[test]
    fn flex_pack_values() {
        let flex = by_id(2).unwrap();
        assert_eq!(flex.full_mv(), 24_600);
        assert_eq!(flex.empty_mv(), 19_200);
        assert_eq!(flex.load_floor_mv(), 17_400);
        assert_eq!(flex.default_resistance_mohm(), 130);
    }

    #[test]
    fn percent_clamps_at_both_ends() {
        let flex = by_id(2).unwrap();
        assert_eq!(flex.permille_for_rest_mv(25_200), 1_000);
        assert_eq!(flex.permille_for_rest_mv(30_000), 1_000);
        assert_eq!(flex.permille_for_rest_mv(19_200), 0);
        assert_eq!(flex.permille_for_rest_mv(0), 0);
    }

    #[test]
    fn percent_on_curve_points() {
        let flex = by_id(2).unwrap();
        assert_eq!(flex.permille_for_rest_mv(3_840 * 6), 500);
        assert_eq!(flex.permille_for_rest_mv(3_610 * 6), 50);
    }

    #[test]
    fn percent_interpolates_between_points() {
        let flex = by_id(2).unwrap();
        // Halfway between 3.84 V (50 %) and 3.85 V (55 %) per cell.
        assert_eq!(flex.permille_for_rest_mv(3_845 * 6), 525);
    }

    #[test]
    fn same_voltage_reads_differently_per_preset() {
        // The reason the user must choose: 20 V is mid-charge on 5S, nearly empty on 6S LiPo.
        let tool_5s = by_id(1).unwrap().permille_for_rest_mv(20_000);
        let lipo_6s = by_id(3).unwrap().permille_for_rest_mv(20_000);
        assert!(tool_5s > 600, "{tool_5s}");
        assert!(lipo_6s < 50, "{lipo_6s}");
    }

    #[test]
    fn lifepo4_is_flat_in_the_middle() {
        let lfp = by_id(5).unwrap();
        let span = lfp.permille_for_rest_mv(3_300 * 8) - lfp.permille_for_rest_mv(3_200 * 8);
        // 100 mV per cell covers half the capacity.
        assert_eq!(span, 500);
    }
}
