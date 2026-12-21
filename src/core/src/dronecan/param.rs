//! Serving `param.GetSet` and `param.ExecuteOpcode` from the parameter table: DPS's [`Params`] as
//! a `pundercan` [`ParamTable`]. The GetSet and opcode rules are `pundercan::dronecan::param`.

use crate::params::{self, ParamId, Params};
use pundercan::dronecan::param::{ParamDef, ParamTable, ParamValue};

pub use pundercan::dronecan::param::{Opcode, execute_opcode_response, get_set, opcode};

fn to_param(v: params::Value) -> ParamValue {
    match v {
        params::Value::Int(i) => ParamValue::Int(i),
        params::Value::Real(r) => ParamValue::Real(r),
    }
}

impl ParamTable for Params {
    type Id = ParamId;

    fn by_name(&self, name: &str) -> Option<ParamId> {
        ParamId::from_name(name)
    }

    fn by_index(&self, index: usize) -> Option<ParamId> {
        ParamId::from_index(index)
    }

    fn def(&self, id: ParamId) -> ParamDef {
        let def = id.def();
        ParamDef {
            name: def.name,
            default: to_param(def.default),
            min: to_param(def.min),
            max: to_param(def.max),
        }
    }

    fn get(&self, id: ParamId) -> ParamValue {
        to_param(Params::get(self, id))
    }

    /// A value of the wrong type or out of range is refused (false), as is the same value.
    fn set(&mut self, id: ParamId, value: ParamValue) -> bool {
        let value = match value {
            ParamValue::Int(i) => params::Value::Int(i),
            ParamValue::Real(r) => params::Value::Real(r),
        };
        Params::set(self, id, value) == Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::DEFS;
    use pundercan::dronecan::types::Bytes;
    use pundercan::dronecan::types::protocol::{
        ExecuteOpcodeRequest, ExecuteOpcodeResponse, GetSetRequest, NumericValue, Value,
    };

    fn by_name(name: &str, value: Value) -> GetSetRequest {
        GetSetRequest {
            index: 0,
            value,
            name: name.into(),
        }
    }

    #[test]
    fn get_by_name() {
        let mut p = Params::default();
        let (r, changed) = get_set(&mut p, &by_name("OC_LIMIT_A", Value::Empty));
        assert_eq!(changed, None);
        assert_eq!(r.name.as_slice(), b"OC_LIMIT_A");
        assert_eq!(r.value, Value::Real(40.0));
        assert_eq!(r.default_value, Value::Real(40.0));
        assert_eq!(r.min_value, NumericValue::Real(5.0));
        assert_eq!(r.max_value, NumericValue::Real(60.0));
    }

    #[test]
    fn get_by_index_walks_the_table() {
        let mut p = Params::default();
        for (i, d) in DEFS.iter().enumerate() {
            let req = GetSetRequest {
                index: i as u16,
                value: Value::Empty,
                name: Bytes::new(),
            };
            let (r, _) = get_set(&mut p, &req);
            assert_eq!(r.name.as_slice(), d.name.as_bytes());
        }
        let past = GetSetRequest {
            index: DEFS.len() as u16,
            ..Default::default()
        };
        let (r, _) = get_set(&mut p, &past);
        assert!(r.name.is_empty());
        assert_eq!(r.value, Value::Empty);
    }

    #[test]
    fn unknown_name() {
        let mut p = Params::default();
        let (r, changed) = get_set(&mut p, &by_name("NOPE", Value::Integer(1)));
        assert!(r.name.is_empty());
        assert_eq!(changed, None);
        let (r, _) = get_set(
            &mut p,
            &GetSetRequest {
                name: Bytes::from_slice(&[0xFF]),
                ..Default::default()
            },
        );
        assert!(r.name.is_empty());
    }

    #[test]
    fn set_values() {
        let mut p = Params::default();
        let (r, changed) = get_set(&mut p, &by_name("BATT_PRESET", Value::Integer(2)));
        assert_eq!(changed, Some(ParamId::BattPreset));
        assert_eq!(r.value, Value::Integer(2));
        assert_eq!(p.batt_preset, 2);

        let (_, changed) = get_set(&mut p, &by_name("BATT_PRESET", Value::Integer(2)));
        assert_eq!(changed, None);

        let (r, changed) = get_set(&mut p, &by_name("OC_LIMIT_A", Value::Real(25.0)));
        assert_eq!(changed, Some(ParamId::OcLimitA));
        assert_eq!(r.value, Value::Real(25.0));

        let (_, changed) = get_set(&mut p, &by_name("LOWBATT_ACTION", Value::Boolean(0)));
        assert_eq!(changed, Some(ParamId::LowbattAction));
        assert!(!p.lowbatt_cutoff);
    }

    #[test]
    fn rejected_values_return_the_current_one() {
        let mut p = Params::default();
        let (r, changed) = get_set(&mut p, &by_name("BATT_PRESET", Value::Integer(99)));
        assert_eq!(changed, None);
        assert_eq!(r.value, Value::Integer(0));
        let (r, _) = get_set(&mut p, &by_name("BATT_PRESET", Value::String("2".into())));
        assert_eq!(r.value, Value::Integer(0));
        let (r, _) = get_set(&mut p, &by_name("BATT_PRESET", Value::Real(1.5)));
        assert_eq!(r.value, Value::Integer(0));
    }

    #[test]
    fn opcodes() {
        let req = |opcode| ExecuteOpcodeRequest {
            opcode,
            argument: 0,
        };
        assert_eq!(opcode(&req(ExecuteOpcodeRequest::SAVE)), Some(Opcode::Save));
        assert_eq!(
            opcode(&req(ExecuteOpcodeRequest::ERASE)),
            Some(Opcode::Erase)
        );
        assert_eq!(opcode(&req(7)), None);
        assert_eq!(
            execute_opcode_response(true),
            ExecuteOpcodeResponse {
                argument: 0,
                ok: true
            }
        );
    }
}
