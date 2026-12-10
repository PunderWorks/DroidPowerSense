//! Serving `param.GetSet` and `param.ExecuteOpcode` from the parameter table.

use super::types::protocol::{
    ExecuteOpcodeRequest, ExecuteOpcodeResponse, GetSetRequest, GetSetResponse, NumericValue, Value,
};
use crate::params::{self, ParamId, Params};

fn to_dronecan(v: params::Value) -> Value {
    match v {
        params::Value::Int(i) => Value::Integer(i),
        params::Value::Real(r) => Value::Real(r),
    }
}

fn to_numeric(v: params::Value) -> NumericValue {
    match v {
        params::Value::Int(i) => NumericValue::Integer(i),
        params::Value::Real(r) => NumericValue::Real(r),
    }
}

/// Answers a GetSet request. The parameter is found by `name`, or by `index` when the name is
/// empty; an unknown one gets an empty response (empty name), as the standard requires. A
/// non-empty `value` is set first; a value of the wrong type or out of range is ignored and the
/// current value returned, so the client sees it didn't take. Returns the response and, if the
/// value changed, which parameter.
pub fn get_set(params: &mut Params, req: &GetSetRequest) -> (GetSetResponse, Option<ParamId>) {
    let id = if req.name.is_empty() {
        ParamId::from_index(req.index as usize)
    } else {
        core::str::from_utf8(req.name.as_slice())
            .ok()
            .and_then(ParamId::from_name)
    };
    let Some(id) = id else {
        return (GetSetResponse::default(), None);
    };

    let new_value = match req.value {
        Value::Integer(i) => Some(params::Value::Int(i)),
        Value::Real(r) => Some(params::Value::Real(r)),
        Value::Boolean(b) => Some(params::Value::Int(b as i64)),
        Value::Empty | Value::String(_) => None,
    };
    let changed = match new_value {
        Some(v) => params.set(id, v) == Ok(true),
        None => false,
    };

    let def = id.def();
    let response = GetSetResponse {
        value: to_dronecan(params.get(id)),
        default_value: to_dronecan(def.default),
        max_value: to_numeric(def.max),
        min_value: to_numeric(def.min),
        name: def.name.into(),
    };
    (response, changed.then_some(id))
}

/// What an ExecuteOpcode request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opcode {
    /// Save the current parameters to flash.
    Save,
    /// Restore the defaults and clear the saved record.
    Erase,
}

/// `None` for an opcode the standard doesn't define; reply with [`execute_opcode_response`]`(false)`.
pub fn opcode(req: &ExecuteOpcodeRequest) -> Option<Opcode> {
    match req.opcode {
        ExecuteOpcodeRequest::SAVE => Some(Opcode::Save),
        ExecuteOpcodeRequest::ERASE => Some(Opcode::Erase),
        _ => None,
    }
}

pub fn execute_opcode_response(ok: bool) -> ExecuteOpcodeResponse {
    ExecuteOpcodeResponse { argument: 0, ok }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dronecan::types::Bytes;
    use crate::params::DEFS;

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
