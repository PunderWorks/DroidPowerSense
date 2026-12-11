//! Checks every data type signature in `dps_core::dronecan::types` against its `.uavcan` file.
//!
//! The signature seeds the multi-frame transfer CRC, so a mismatch means a receiver silently drops
//! every long transfer. It is computed from the definition, the way pydronecan does it
//! (`dsdl/parser.py`, `get_dsdl_signature_source_definition` and `get_data_type_signature`): the
//! normalized definition (full name, then fields with their cast mode and no comments or constants)
//! is hashed with CRC-64-WE, and each nested type's signature is folded in.
//!
//! The standard types are checked against the signatures published in dronecan_dsdlc's generated
//! headers, which proves this implementation; the vendor types are then checked with it. The
//! standard definitions are copied from the DroneCAN DSDL repository into `fixtures/dsdl/`; the
//! vendor ones are the repository's own `dsdl/punderworks/`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use dps_core::dronecan::crc::Crc64We;
use dps_core::dronecan::types::{Message, Service, file, power, protocol, punderworks};

struct Dsdl {
    /// Full type name to its file.
    files: HashMap<String, PathBuf>,
}

impl Dsdl {
    fn load(roots: &[PathBuf]) -> Self {
        let mut files = HashMap::new();
        for root in roots {
            collect(root, root, &mut files);
        }
        Self { files }
    }

    fn signature(&self, full_name: &str) -> u64 {
        let path = self
            .files
            .get(full_name)
            .unwrap_or_else(|| panic!("no definition for {full_name}"));
        let text = fs::read_to_string(path).unwrap();
        let namespace = full_name.rsplit_once('.').map_or("", |(ns, _)| ns);

        let mut normalized = format!("{full_name}\n");
        let mut nested = Vec::new();
        let mut section = Vec::new();
        let mut union = false;
        let mut sections = Vec::new();
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap().trim();
            if line.is_empty() {
                continue;
            }
            if line == "---" {
                sections.push((union, std::mem::take(&mut section)));
                union = false;
                continue;
            }
            if line == "@union" {
                union = true;
                continue;
            }
            if line.split_whitespace().any(|t| t == "=") {
                continue; // a constant (`uint8 NAME = value`); `[<=N]` is not one
            }
            let (field, compound) = normalize_field(line, namespace);
            if let Some(c) = compound {
                nested.push(c);
            }
            section.push(field);
        }
        sections.push((union, section));

        // adjoin() each section; services put "\n---\n" between request and response.
        for (i, (union, fields)) in sections.iter().enumerate() {
            if i == 1 {
                normalized.push_str("\n---\n");
            }
            if *union {
                normalized.push_str("\n@union\n");
            }
            normalized.push_str(&fields.join("\n"));
            normalized.push('\n');
        }
        let normalized = normalized
            .trim()
            .replace("\n\n\n", "\n")
            .replace("\n\n", "\n");

        let mut crc = Crc64We::new();
        crc.add(normalized.as_bytes());
        let mut sig = Crc64We::extend(crc.value());
        for name in nested {
            let field_sig = self.signature(&name);
            let current = sig.value();
            sig.add(&field_sig.to_le_bytes());
            sig.add(&current.to_le_bytes());
        }
        sig.value()
    }
}

/// Indexes `*.uavcan` under `dir` by full name: the directory path below `root` is the namespace,
/// and the file name is `[ID.]Name.uavcan`.
fn collect(root: &Path, dir: &Path, files: &mut HashMap<String, PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, files);
        } else if path.extension().is_some_and(|e| e == "uavcan") {
            let stem = path.file_stem().unwrap().to_str().unwrap();
            let short = stem.rsplit('.').next().unwrap();
            let ns: Vec<_> = path
                .parent()
                .unwrap()
                .strip_prefix(root)
                .unwrap()
                .components()
                .map(|c| c.as_os_str().to_str().unwrap().to_owned())
                .collect();
            files.insert(format!("{}.{short}", ns.join(".")), path);
        }
    }
}

/// A field line normalized as pydronecan writes it, and the full name of its type if compound.
fn normalize_field(line: &str, namespace: &str) -> (String, Option<String>) {
    let mut tokens: Vec<&str> = line.split_whitespace().collect();
    let cast = match tokens[0] {
        "saturated" | "truncated" => tokens.remove(0),
        _ => "saturated",
    };
    let type_token = tokens[0];
    if type_token.starts_with("void") {
        return (type_token.to_owned(), None);
    }
    let name = tokens[1];
    let (base, array) = match type_token.find('[') {
        Some(i) => (&type_token[..i], Some(&type_token[i..])),
        None => (type_token, None),
    };
    let array = array.map(|a| {
        let inner = &a[1..a.len() - 1];
        if let Some(n) = inner.strip_prefix("<=") {
            format!("[<={n}]")
        } else if let Some(n) = inner.strip_prefix('<') {
            format!("[<={}]", n.parse::<u32>().unwrap() - 1)
        } else {
            format!("[{inner}]")
        }
    });
    let is_primitive = base == "bool"
        || ["uint", "int", "float"].iter().any(|p| {
            base.strip_prefix(p)
                .is_some_and(|bits| bits.parse::<u8>().is_ok())
        });
    let (typedef, compound) = if is_primitive {
        (format!("{cast} {base}"), None)
    } else {
        let full = if base.contains('.') {
            base.to_owned()
        } else {
            format!("{namespace}.{base}")
        };
        (full.clone(), Some(full))
    };
    (
        format!("{typedef}{} {name}", array.unwrap_or_default()),
        compound,
    )
}

fn dsdl() -> Dsdl {
    let core = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    Dsdl::load(&[core.join("tests/fixtures/dsdl"), core.join("../../dsdl")])
}

#[test]
fn standard_signatures_match_dronecan() {
    let d = dsdl();
    // Values from dronecan_dsdlc's generated headers (e.g. iNav's
    // lib/main/Dronecan/dsdlc_generated), which the constants in `types` must equal too.
    let published = [
        (
            "uavcan.protocol.NodeStatus",
            0x0F08_68D0_C1A7_C6F1,
            protocol::NodeStatus::SIGNATURE,
        ),
        (
            "uavcan.protocol.GetNodeInfo",
            0xEE46_8A81_21C4_6A9E,
            protocol::GetNodeInfo::SIGNATURE,
        ),
        (
            "uavcan.protocol.RestartNode",
            0x569E_0539_4A30_17F0,
            protocol::RestartNode::SIGNATURE,
        ),
        (
            "uavcan.protocol.param.GetSet",
            0xA7B6_22F9_39D1_A4D5,
            protocol::GetSet::SIGNATURE,
        ),
        (
            "uavcan.protocol.param.ExecuteOpcode",
            0x3B13_1AC5_EB69_D2CD,
            protocol::ExecuteOpcode::SIGNATURE,
        ),
        (
            "uavcan.protocol.file.BeginFirmwareUpdate",
            0xB7D7_25DF_7272_4126,
            file::BeginFirmwareUpdate::SIGNATURE,
        ),
        (
            "uavcan.protocol.file.GetInfo",
            0x5004_891E_E8A2_7531,
            file::GetInfo::SIGNATURE,
        ),
        (
            "uavcan.protocol.file.Read",
            0x8DCD_CA93_9F33_F678,
            file::Read::SIGNATURE,
        ),
        (
            "uavcan.equipment.power.BatteryInfo",
            0x249C_2654_8A71_1966,
            power::BatteryInfo::SIGNATURE,
        ),
        (
            "uavcan.equipment.power.CircuitStatus",
            0x8313_D33D_0DDD_A115,
            power::CircuitStatus::SIGNATURE,
        ),
    ];
    for (name, expected, constant) in published {
        assert_eq!(
            d.signature(name),
            expected,
            "{name}: computed {:#018X}",
            d.signature(name)
        );
        assert_eq!(constant, expected, "{name}: constant");
    }
}

#[test]
fn nested_standard_signatures_match_dronecan() {
    let d = dsdl();
    let published = [
        ("uavcan.protocol.SoftwareVersion", 0xDD46_FD37_6527_FEA1),
        ("uavcan.protocol.HardwareVersion", 0x0AD5_C4C9_33F4_A0C4),
        ("uavcan.protocol.param.Empty", 0x6C4D_0E8E_F373_61DF),
        ("uavcan.protocol.param.NumericValue", 0x0DA6_D6FE_A22E_3587),
        ("uavcan.protocol.param.Value", 0x29F1_4BF4_8472_7267),
    ];
    for (name, expected) in published {
        assert_eq!(
            d.signature(name),
            expected,
            "{name}: computed {:#018X}",
            d.signature(name)
        );
    }
}

#[test]
fn vendor_signatures_match_their_dsdl() {
    let d = dsdl();
    let vendor = [
        ("punderworks.power.Event", punderworks::Event::SIGNATURE),
        (
            "punderworks.power.BoardStatus",
            punderworks::BoardStatus::SIGNATURE,
        ),
        ("punderworks.power.Command", punderworks::Command::SIGNATURE),
        (
            "punderworks.power.GetBatteryPreset",
            punderworks::GetBatteryPreset::SIGNATURE,
        ),
    ];
    let mut wrong = Vec::new();
    for (name, constant) in vendor {
        let computed = d.signature(name);
        if computed != constant {
            wrong.push(format!("{name}: {computed:#018X}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "signatures don't match the .uavcan files:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn ids_match_file_names() {
    let d = dsdl();
    let id_of = |full: &str| -> u32 {
        let stem = d.files[full]
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        stem.split('.').next().unwrap().parse().unwrap()
    };
    assert_eq!(
        id_of("punderworks.power.Event"),
        punderworks::Event::ID as u32
    );
    assert_eq!(
        id_of("punderworks.power.BoardStatus"),
        punderworks::BoardStatus::ID as u32
    );
    assert_eq!(
        id_of("punderworks.power.Command"),
        punderworks::Command::ID as u32
    );
    assert_eq!(
        id_of("punderworks.power.GetBatteryPreset"),
        punderworks::GetBatteryPreset::ID as u32
    );
    assert_eq!(
        id_of("uavcan.protocol.NodeStatus"),
        protocol::NodeStatus::ID as u32
    );
    assert_eq!(
        id_of("uavcan.protocol.param.GetSet"),
        protocol::GetSet::ID as u32
    );
    assert_eq!(
        id_of("uavcan.equipment.power.BatteryInfo"),
        power::BatteryInfo::ID as u32
    );
}
