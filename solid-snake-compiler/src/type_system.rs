//! The type system carved out of the lowering mega-pass: the per-variable type environment and the
//! pure operations over types (substitution, unification, and name mangling). Keeping these here
//! gives type resolution a dedicated home with a self-contained, testable API, rather than being
//! entangled with lowering.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ast::{IntermediateType, Span, TypeParam};
use crate::error_reporting::CompileError;

/// Per-variable type and liveness bookkeeping, keyed by variable id. Types are resolved into this map
/// as lowering learns them, so later passes read a variable's type by id.
#[derive(Debug, Clone, Default)]
pub struct VarTypeMap {
    map: BTreeMap<usize, VarTypeMapData>,
}

impl VarTypeMap {
    pub fn new() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }

    /// The resolved type of a variable, or `Indeterminate` if none is recorded yet.
    pub fn get_type(&self, id: usize) -> IntermediateType {
        self.map
            .get(&id)
            .map(|v| v.typ.clone())
            .unwrap_or(IntermediateType::Indeterminate)
    }

    /// Record or refine a variable's type. An existing type is merged with the new one through the
    /// hint rules (so a `Number` narrows to `Int`, and a genuine mismatch is an error the caller
    /// surfaces). Returns the conflict rather than reporting it, to keep the environment free of the
    /// error sink.
    pub fn set_type(
        &mut self,
        id: usize,
        typ: IntermediateType,
        span: Span,
    ) -> Result<(), CompileError> {
        if let Some(var) = self.map.get_mut(&id) {
            match var.typ.try_apply_type_hint(&typ, span) {
                Ok(new_typ) => {
                    var.typ = new_typ;
                    Ok(())
                }
                Err(error) => Err(error),
            }
        } else {
            self.map.insert(id, VarTypeMapData::with_type(typ));
            Ok(())
        }
    }

    pub fn get_var_scope_id(&self, id: usize) -> Option<usize> {
        self.map.get(&id).map(|v| v.scope_id)
    }

    pub fn set_scope_id(&mut self, id: usize, scope_id: usize) {
        self.map.entry(id).or_default().scope_id = scope_id;
    }

    pub fn set_last_accessed(&mut self, id: usize, accessed: usize) {
        self.map.entry(id).or_default().last_accessed = Some(accessed);
    }

    pub fn get_repeat_entered_at(&self, id: usize) -> Option<usize> {
        self.map.get(&id).and_then(|v| v.repeat_entered_at)
    }

    pub fn get_repeat_write_at(&self, id: usize) -> Option<usize> {
        self.map.get(&id).and_then(|v| v.repeat_write_at)
    }

    pub fn set_repeat_entered_at(&mut self, id: usize, entered: usize) {
        self.map.entry(id).or_default().repeat_entered_at = Some(entered);
    }

    pub fn set_repeat_write_at(&mut self, id: usize, written: usize) {
        self.map.entry(id).or_default().repeat_write_at = Some(written);
    }
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub struct VarTypeMapData {
    pub typ: IntermediateType,
    pub scope_id: usize,
    pub last_accessed: Option<usize>,
    pub repeat_entered_at: Option<usize>,
    pub repeat_write_at: Option<usize>,
}

impl Default for VarTypeMapData {
    fn default() -> Self {
        Self {
            typ: IntermediateType::Indeterminate,
            scope_id: 0,
            last_accessed: None,
            repeat_entered_at: None,
            repeat_write_at: None,
        }
    }
}

impl VarTypeMapData {
    fn with_type(typ: IntermediateType) -> Self {
        Self {
            typ,
            ..Self::default()
        }
    }
}

/// The well-known finalizer protocol. A conforming type's `delete(self)` is recorded as its
/// descriptor's finalizer and run by the runtime when the object is reclaimed, never called directly.
pub const DELETE_PROTOCOL: &str = "Delete";

/// One method a protocol requires: its name, the explicit parameter types (not counting `self`), and
/// its return type. A conforming type must provide a matching method.
#[derive(Debug, Clone)]
pub struct ProtocolMethod {
    pub name: String,
    pub params: Vec<IntermediateType>,
    pub ret: Option<IntermediateType>,
    pub span: Span,
}

/// The protocols in scope and which types conform to them. Conformance is nominal, recorded by name
/// during analysis and consulted for generic bound checks and the `Delete` finalizer.
#[derive(Debug, Clone, Default)]
pub struct ProtocolRegistry {
    protocol_table: HashMap<String, ProtocolDecl>,
    conformances: HashMap<String, HashSet<String>>,
}

/// A registered protocol: its type parameters (empty for a monomorphic protocol) and its required
/// methods, whose signatures may reference the parameters. Conformance checks substitute a
/// reference's type arguments into the signatures before matching.
#[derive(Debug, Clone)]
pub struct ProtocolDecl {
    pub type_params: Vec<TypeParam>,
    pub methods: Vec<ProtocolMethod>,
}

impl ProtocolRegistry {
    /// A registry seeded with the built-in `Delete` protocol so `type T(Delete):` resolves.
    pub fn new() -> Self {
        let mut protocol_table = HashMap::new();
        protocol_table.insert(
            DELETE_PROTOCOL.to_string(),
            ProtocolDecl {
                type_params: Vec::new(),
                methods: vec![ProtocolMethod {
                    name: "delete".to_string(),
                    params: Vec::new(),
                    ret: None,
                    span: Span::default(),
                }],
            },
        );
        Self {
            protocol_table,
            conformances: HashMap::new(),
        }
    }

    pub fn has_protocol(&self, name: &str) -> bool {
        self.protocol_table.contains_key(name)
    }

    /// Register a protocol's type parameters and required methods. Returns false if the name is
    /// already taken.
    pub fn register_protocol(
        &mut self,
        name: String,
        type_params: Vec<TypeParam>,
        methods: Vec<ProtocolMethod>,
    ) -> bool {
        if self.protocol_table.contains_key(&name) {
            return false;
        }
        self.protocol_table
            .insert(name, ProtocolDecl { type_params, methods });
        true
    }

    pub fn protocol_decl(&self, name: &str) -> Option<&ProtocolDecl> {
        self.protocol_table.get(name)
    }

    /// Record that a type conforms to a protocol.
    pub fn record_conformance(&mut self, type_name: &str, protocol: &str) {
        self.conformances
            .entry(type_name.to_string())
            .or_default()
            .insert(protocol.to_string());
    }

    /// Whether a type conforms to a protocol.
    pub fn conforms(&self, type_name: &str, protocol: &str) -> bool {
        self.conformances
            .get(type_name)
            .is_some_and(|s| s.contains(protocol))
    }
}

/// The internal function-table key for a method, mangling the owning type into the name. Method
/// identifiers cannot contain a dot, so this never collides with a free function. Method calls
/// compute the same key from the receiver's type.
pub fn method_fn_name(type_name: &str, method_name: &str) -> String {
    format!("{type_name}.{method_name}")
}

/// The function-table link name for an overload, the name with each parameter type appended. A type
/// cannot contain `$` in its display, so this does not collide with a plain name.
pub fn mangle_overload(name: &str, params: &[IntermediateType]) -> String {
    let mut out = name.to_string();
    for p in params {
        out.push('$');
        out.push_str(&p.to_string());
    }
    out
}

/// The key for a generic instance, the template name with each type argument appended in parameter
/// order. A repeated instantiation mangles to the same name, so each is registered once.
pub fn mangle_instance(
    template_name: &str,
    type_params: &[TypeParam],
    bindings: &HashMap<String, IntermediateType>,
) -> String {
    let mut out = template_name.to_string();
    for tp in type_params {
        let arg = bindings
            .get(&tp.name)
            .map(|t| t.to_string())
            .unwrap_or_else(|| "?".to_string());
        out.push('$');
        out.push_str(&arg);
    }
    out
}

/// Substitute bound type parameters within a type, recursing through containers so a parameter nested
/// anywhere is replaced. A bare type parameter appears as `Custom { name }`; an applied reference such
/// as `Iterator[T]` appears as `Generic`, whose arguments are substituted in place.
pub fn substitute_type(
    ty: &IntermediateType,
    bindings: &HashMap<String, IntermediateType>,
) -> IntermediateType {
    match ty {
        IntermediateType::Custom { name } => {
            bindings.get(name).cloned().unwrap_or_else(|| ty.clone())
        }
        IntermediateType::Generic { name, args } => IntermediateType::Generic {
            name: name.clone(),
            args: args.iter().map(|a| substitute_type(a, bindings)).collect(),
        },
        IntermediateType::Array { inner } => IntermediateType::Array {
            inner: Box::new(substitute_type(inner, bindings)),
        },
        IntermediateType::List { inner } => IntermediateType::List {
            inner: Box::new(substitute_type(inner, bindings)),
        },
        IntermediateType::Tuple { inner } => IntermediateType::Tuple {
            inner: inner.iter().map(|t| substitute_type(t, bindings)).collect(),
        },
        IntermediateType::Object { properties } => IntermediateType::Object {
            properties: properties
                .iter()
                .map(|(k, v)| (k.clone(), substitute_type(v, bindings)))
                .collect(),
        },
        IntermediateType::Indirect { target } => IntermediateType::Indirect {
            target: Box::new(substitute_type(target, bindings)),
        },
        other => other.clone(),
    }
}

/// Infer type-parameter bindings by matching a template type against a concrete one, recursing
/// through containers. A template `Array[T]` against a concrete `Array[Int]` binds `T = Int`. A
/// conflicting binding for the same parameter is returned as `(name, existing, got)` for the caller
/// to report.
pub fn unify_type_params(
    template: &IntermediateType,
    concrete: &IntermediateType,
    type_param_names: &HashSet<String>,
    bindings: &mut HashMap<String, IntermediateType>,
) -> Result<(), (String, IntermediateType, IntermediateType)> {
    match template {
        IntermediateType::Custom { name } if type_param_names.contains(name) => {
            match bindings.get(name) {
                Some(existing) if existing != concrete => {
                    Err((name.clone(), existing.clone(), concrete.clone()))
                }
                _ => {
                    bindings.insert(name.clone(), concrete.clone());
                    Ok(())
                }
            }
        }
        IntermediateType::Array { inner: t } => {
            if let IntermediateType::Array { inner: c } = concrete {
                unify_type_params(t, c, type_param_names, bindings)
            } else {
                Ok(())
            }
        }
        IntermediateType::List { inner: t } => {
            if let IntermediateType::List { inner: c } = concrete {
                unify_type_params(t, c, type_param_names, bindings)
            } else {
                Ok(())
            }
        }
        IntermediateType::Generic { args: t_args, .. } => {
            if let IntermediateType::Generic { args: c_args, .. } = concrete {
                for (t, c) in t_args.iter().zip(c_args.iter()) {
                    unify_type_params(t, c, type_param_names, bindings)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::IntermediateType;

    fn span() -> Span {
        Span {
            start: 0,
            end: 0,
            line: 0,
            column: 0,
            source: crate::ast::SourceId::UNATTRIBUTED,
        }
    }

    #[test]
    fn set_and_get_type() {
        let mut m = VarTypeMap::new();
        m.set_type(1, IntermediateType::Int, span()).unwrap();
        assert_eq!(m.get_type(1), IntermediateType::Int);
        assert_eq!(m.get_type(99), IntermediateType::Indeterminate);
    }

    #[test]
    fn set_type_narrows_number_to_int() {
        let mut m = VarTypeMap::new();
        m.set_type(1, IntermediateType::Number, span()).unwrap();
        m.set_type(1, IntermediateType::Int, span()).unwrap();
        assert_eq!(m.get_type(1), IntermediateType::Int);
    }

    #[test]
    fn set_type_conflict_is_reported() {
        let mut m = VarTypeMap::new();
        m.set_type(1, IntermediateType::Int, span()).unwrap();
        assert!(m.set_type(1, IntermediateType::Boolean, span()).is_err());
    }

    #[test]
    fn substitute_recurses_into_containers() {
        let mut bindings = HashMap::new();
        bindings.insert("T".to_string(), IntermediateType::Int);
        let ty = IntermediateType::Array {
            inner: Box::new(IntermediateType::Custom { name: "T".to_string() }),
        };
        assert_eq!(
            substitute_type(&ty, &bindings),
            IntermediateType::Array {
                inner: Box::new(IntermediateType::Int)
            }
        );
    }

    #[test]
    fn unify_infers_through_array() {
        let names: HashSet<String> = ["T".to_string()].into_iter().collect();
        let mut bindings = HashMap::new();
        let template = IntermediateType::Array {
            inner: Box::new(IntermediateType::Custom { name: "T".to_string() }),
        };
        let concrete = IntermediateType::Array {
            inner: Box::new(IntermediateType::String),
        };
        unify_type_params(&template, &concrete, &names, &mut bindings).unwrap();
        assert_eq!(bindings.get("T"), Some(&IntermediateType::String));
    }

    #[test]
    fn unify_conflict_is_reported() {
        let names: HashSet<String> = ["T".to_string()].into_iter().collect();
        let mut bindings = HashMap::new();
        let t = IntermediateType::Custom { name: "T".to_string() };
        unify_type_params(&t, &IntermediateType::Int, &names, &mut bindings).unwrap();
        assert!(unify_type_params(&t, &IntermediateType::Boolean, &names, &mut bindings).is_err());
    }
}
