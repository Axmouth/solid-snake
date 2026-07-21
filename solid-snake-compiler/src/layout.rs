//! Nominal struct layouts and the runtime descriptor table, carved out of the lowering mega-pass.
//! This owns how a type maps to a heap object (field offsets, size) and how descriptor ids are
//! handed out for structs, arrays, and the growable list, keeping that memory-layout concern in one
//! place with a self-contained API.

use std::collections::HashMap;

use solid_snake_vm::executor::interpreted::implimentation::Descriptor;

use crate::ast::IntermediateType;
use crate::intermediate_pass1::OBJECT_HEADER_SIZE;

/// Resolved layout of a nominal struct: its descriptor id and its fields with byte offsets.
#[derive(Debug, Clone)]
pub struct StructLayout {
    /// Descriptor id, the type's runtime identity.
    pub id: usize,
    /// Fields in declaration order, with byte offsets into the heap object.
    pub fields: Vec<StructFieldLayout>,
}

impl StructLayout {
    pub fn field(&self, name: &str) -> Option<&StructFieldLayout> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Total heap size of an instance: the header plus one slot per field.
    pub fn size(&self) -> usize {
        OBJECT_HEADER_SIZE + self.fields.len() * std::mem::size_of::<u64>()
    }
}

#[derive(Debug, Clone)]
pub struct StructFieldLayout {
    pub name: String,
    pub typ: IntermediateType,
    pub offset: usize,
}

/// A tagged-union enum layout: its variants, each backed by a struct layout in the struct table
/// (keyed `Enum.Variant`) whose descriptor id doubles as the runtime tag. The enum type itself is
/// never a descriptor; a value of the enum type points to one of its variant objects.
#[derive(Debug, Clone)]
pub struct EnumLayout {
    pub name: String,
    pub variants: Vec<EnumVariantLayout>,
}

impl EnumLayout {
    pub fn variant(&self, name: &str) -> Option<&EnumVariantLayout> {
        self.variants.iter().find(|v| v.name == name)
    }
}

/// One variant of an enum: its source name and the struct-table key of its backing layout.
#[derive(Debug, Clone)]
pub struct EnumVariantLayout {
    pub name: String,
    /// The struct-table key of the variant's backing layout, `Enum.Variant`.
    pub struct_name: String,
}

/// The positional field name of a variant payload slot, `_0`, `_1`, ...
pub fn variant_field_name(index: usize) -> String {
    format!("_{index}")
}

/// The struct-table key for a variant's backing layout, `Enum.Variant`. A dot cannot appear in a
/// user identifier, so this never collides with a struct name.
pub fn variant_struct_name(enum_name: &str, variant: &str) -> String {
    format!("{enum_name}.{variant}")
}

/// A registered array descriptor: its element type, the descriptor id it holds, and whether elements
/// are references (so the runtime traces them on free).
#[derive(Debug, Clone)]
struct ArrayDescriptor {
    inner: IntermediateType,
    id: usize,
    elem_ref: bool,
}

/// Whether a value of this type is a heap reference the runtime must trace and reference count.
/// Shared by field/element layout and by assignment lowering, which must release a reference
/// variable's old value on reassignment.
pub fn is_reference(typ: &IntermediateType) -> bool {
    matches!(
        typ,
        IntermediateType::Custom { .. }
            | IntermediateType::String
            | IntermediateType::Array { .. }
            | IntermediateType::List { .. }
            | IntermediateType::Map { .. }
            | IntermediateType::StrBuf
    )
}

/// The nominal struct layouts and the descriptor-id allocations for structs, arrays, and the list.
/// Descriptor ids are dense: structs take the up-front ids, and dynamically discovered descriptors
/// (arrays, the list, generic type instances) take ids from a monotonic counter, so late
/// registration during lowering never shifts an already-assigned id.
#[derive(Debug, Clone, Default)]
pub struct LayoutRegistry {
    struct_table: HashMap<String, StructLayout>,
    /// Enum layouts by enum name. Each variant's backing layout lives in `struct_table`.
    enum_table: HashMap<String, EnumLayout>,
    /// Bare variant name to its (enum name, variant struct key), for resolving `Ok(..)` at a
    /// construction or match site without qualification. Variant names are unique across enums.
    variant_index: HashMap<String, (String, String)>,
    arrays: Vec<ArrayDescriptor>,
    list_descriptor: Option<usize>,
    map_descriptor: Option<usize>,
    strbuf_descriptor: Option<usize>,
    strbuf_backing_descriptor: Option<usize>,
    next_descriptor_id: usize,
}

impl LayoutRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn struct_layout(&self, name: &str) -> Option<&StructLayout> {
        self.struct_table.get(name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.struct_table.contains_key(name)
    }

    /// The number of registered structs, which is also the next up-front struct descriptor id.
    pub fn struct_count(&self) -> usize {
        self.struct_table.len()
    }

    pub fn insert_struct(&mut self, name: String, layout: StructLayout) {
        self.struct_table.insert(name, layout);
    }

    pub fn enum_layout(&self, name: &str) -> Option<&EnumLayout> {
        self.enum_table.get(name)
    }

    pub fn contains_enum(&self, name: &str) -> bool {
        self.enum_table.contains_key(name)
    }

    /// Resolve a bare variant name (`Ok`) to its enum name and backing struct key, for constructing
    /// or matching a variant without qualification.
    pub fn variant_owner(&self, variant: &str) -> Option<&(String, String)> {
        self.variant_index.get(variant)
    }

    /// Register an enum layout and index its variants by bare name. The variants' backing struct
    /// layouts must already be inserted via `insert_struct`. For non-generic enums only.
    pub fn insert_enum(&mut self, layout: EnumLayout) {
        for v in &layout.variants {
            self.variant_index
                .insert(v.name.clone(), (layout.name.clone(), v.struct_name.clone()));
        }
        self.enum_table.insert(layout.name.clone(), layout);
    }

    /// Register a monomorphized generic-enum instance (keyed by its mangled name). Its variants are
    /// not put in the bare-name index, since a bare variant name (`Ok`) is shared across every
    /// instance and is resolved through the generic template instead.
    pub fn insert_enum_instance(&mut self, layout: EnumLayout) {
        self.enum_table.insert(layout.name.clone(), layout);
    }

    /// Freeze the boundary between up-front struct ids and dynamically allocated ids. Called once the
    /// non-generic structs are collected, so arrays, the list, and generic instances follow them.
    pub fn seed_dynamic_ids(&mut self) {
        self.next_descriptor_id = self.struct_table.len();
    }

    /// Allocate the next descriptor id from the monotonic counter.
    pub fn alloc_descriptor_id(&mut self) -> usize {
        let id = self.next_descriptor_id;
        self.next_descriptor_id += 1;
        id
    }

    /// The universal descriptor id for growable lists, allocated on first use. One descriptor serves
    /// every element type: a list's only reference field is its backing array, whose own descriptor
    /// traces the elements.
    pub fn list_descriptor_id(&mut self) -> usize {
        if let Some(id) = self.list_descriptor {
            return id;
        }
        let id = self.alloc_descriptor_id();
        self.list_descriptor = Some(id);
        id
    }

    /// The universal descriptor id for maps, allocated on first use. One descriptor serves every map;
    /// whether values are references is stored in each map object, and keys are always strings.
    pub fn map_descriptor_id(&mut self) -> usize {
        if let Some(id) = self.map_descriptor {
            return id;
        }
        let id = self.alloc_descriptor_id();
        self.map_descriptor = Some(id);
        id
    }

    /// The string buffer's descriptor id, allocated on first use. One descriptor serves every
    /// buffer: list-shaped, tracing only the backing field (`plans/GROWABLE_BUFFER.md`).
    pub fn strbuf_descriptor_id(&mut self) -> usize {
        if let Some(id) = self.strbuf_descriptor {
            return id;
        }
        let id = self.alloc_descriptor_id();
        self.strbuf_descriptor = Some(id);
        id
    }

    /// The buffer's byte backing descriptor id: a non-ref array, so freeing never traces bytes.
    pub fn strbuf_backing_descriptor_id(&mut self) -> usize {
        if let Some(id) = self.strbuf_backing_descriptor {
            return id;
        }
        let id = self.alloc_descriptor_id();
        self.strbuf_backing_descriptor = Some(id);
        id
    }

    /// Descriptor id for an array with the given element type, creating one on first use.
    pub fn get_or_create_array_descriptor(&mut self, inner: &IntermediateType) -> usize {
        if let Some(existing) = self.arrays.iter().find(|a| &a.inner == inner) {
            return existing.id;
        }
        let id = self.alloc_descriptor_id();
        self.arrays.push(ArrayDescriptor {
            inner: inner.clone(),
            id,
            elem_ref: is_reference(inner),
        });
        id
    }

    /// The runtime descriptor table, indexed by descriptor id. `finalizer_for` resolves a struct's
    /// finalizer function id (the `Delete` protocol's `delete`), supplied by the caller since it needs
    /// the protocol and function registries.
    pub fn descriptors(&self, finalizer_for: impl Fn(&str) -> Option<u64>) -> Vec<Descriptor> {
        use solid_snake_vm::executor::interpreted::opcode_impl::memory::{
            ARRAY_DATA_OFFSET, GROWABLE_BACKING_OFFSET, GROWABLE_HEADER_SIZE, MAP_OBJ_SIZE,
        };

        // Descriptors are placed by id into a dense table, sized to the highest id handed out.
        let total = self.next_descriptor_id.max(self.struct_table.len());
        let mut descriptors = vec![
            Descriptor {
                size: 0,
                ref_field_offsets: Vec::new(),
                finalizer: None,
                array_elem_ref: None,
                is_map: false,
            };
            total
        ];
        for (name, layout) in self.struct_table.iter() {
            descriptors[layout.id] = Descriptor {
                size: layout.size() as u32,
                ref_field_offsets: layout
                    .fields
                    .iter()
                    .filter(|f| is_reference(&f.typ))
                    .map(|f| f.offset as u32)
                    .collect(),
                finalizer: finalizer_for(name),
                array_elem_ref: None,
                is_map: false,
            };
        }
        // The one list descriptor, placed at its allocated id if any list was built.
        if let Some(list_id) = self.list_descriptor {
            descriptors[list_id] = Descriptor {
                size: GROWABLE_HEADER_SIZE as u32,
                ref_field_offsets: vec![GROWABLE_BACKING_OFFSET as u32],
                finalizer: None,
                array_elem_ref: None,
                is_map: false,
            };
        }
        // The string buffer: list-shaped, one traced field (the backing), and its byte backing, a
        // non-ref array freed without tracing.
        if let Some(id) = self.strbuf_descriptor {
            descriptors[id] = Descriptor {
                size: GROWABLE_HEADER_SIZE as u32,
                ref_field_offsets: vec![GROWABLE_BACKING_OFFSET as u32],
                finalizer: None,
                array_elem_ref: None,
                is_map: false,
            };
        }
        if let Some(id) = self.strbuf_backing_descriptor {
            // Deliberately shaped as a non-ref array descriptor (`array_elem_ref: Some(false)`),
            // so the tracing code treats the byte backing by array rules and never traces its
            // bytes. There is no `IntermediateType` for bytes to key the array cache on, so it
            // gets its own id rather than going through `get_or_create_array_descriptor`.
            descriptors[id] = Descriptor {
                size: ARRAY_DATA_OFFSET as u32,
                ref_field_offsets: Vec::new(),
                finalizer: None,
                array_elem_ref: Some(false),
                is_map: false,
            };
        }
        // The one map descriptor. Its release traces the entries table (keys, and values when they
        // are references), read from the map object rather than the descriptor.
        if let Some(map_id) = self.map_descriptor {
            descriptors[map_id] = Descriptor {
                size: MAP_OBJ_SIZE as u32,
                ref_field_offsets: Vec::new(),
                finalizer: None,
                array_elem_ref: None,
                is_map: true,
            };
        }
        // Array descriptors, each at its allocated id, recording whether elements are references.
        for array in &self.arrays {
            descriptors[array.id] = Descriptor {
                size: OBJECT_HEADER_SIZE as u32 + std::mem::size_of::<u64>() as u32,
                ref_field_offsets: Vec::new(),
                finalizer: None,
                array_elem_ref: Some(array.elem_ref),
                is_map: false,
            };
        }
        descriptors
    }
}
