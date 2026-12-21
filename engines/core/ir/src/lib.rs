//! Word-level model IR (`informal-ir`) with lossless Btor2 parsing/printing
//! and RTL semantic sidecar metadata (`svmeta/v1`).
//!
//! The core IR faithfully mirrors Btor2 (word-level transition systems with
//! bit-vectors and arrays) so any HWMCC model round-trips losslessly through
//! [`parse`] and [`print()`]. Higher-level RTL structural hints are carried in
//! [`SvMeta`] as untrusted advisory metadata.

#![warn(missing_docs)]

pub mod btor2;
pub mod features;
pub mod svmeta;
pub mod svmeta_extract;

use serde::Serialize;
use std::collections::BTreeMap;

pub use btor2::{parse, print, ParseError};
pub use features::Features;
pub use svmeta::{
    PartitionMeta, PhaseHint, PhaseKind, RelPredKind, RelationalPred, SignalMeta, SignalRole,
    SvMeta, SvMetaError, SymmetryGroup, SymmetryKind, TaintRoots, SVMETA_SCHEMA_V1,
};
pub use svmeta_extract::extract_from_btor2;

/// A sort: a bit-vector of a given width or an array between two sorts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Sort {
    /// Fixed-width bit-vector sort of the given bit width.
    BitVec(u32),
    /// Uninterpreted array mapping `index` sort to `element` sort (both sort IDs).
    Array {
        /// Sort ID of the array index.
        index: u32,
        /// Sort ID of the array element.
        element: u32,
    },
}

macro_rules! ops {
    ($($v:ident => $s:literal),* $(,)?) => {
        /// Every Btor2 operator except `sort`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        pub enum Op {
            $(#[doc = concat!("Btor2 `", $s, "` operator.")] $v),*
        }
        impl Op {
            /// Slice of all Btor2 operators in declaration order.
            pub const ALL: &'static [Op] = &[$(Op::$v),*];
            /// Canonical lowercase Btor2 keyword for this operator.
            pub fn name(self) -> &'static str { match self { $(Op::$v => $s),* } }
            /// Parse a canonical Btor2 operator keyword into an [`Op`].
            pub fn from_name(s: &str) -> Option<Op> { match s { $($s => Some(Op::$v),)* _ => None } }
        }
    };
}

ops! {
    Input => "input", State => "state", Init => "init", Next => "next",
    Bad => "bad", Constraint => "constraint", Fair => "fair", Justice => "justice", Output => "output",
    Const => "const", Constd => "constd", Consth => "consth", Zero => "zero", One => "one", Ones => "ones",
    Sext => "sext", Uext => "uext", Slice => "slice",
    Not => "not", Inc => "inc", Dec => "dec", Neg => "neg", Redand => "redand", Redor => "redor", Redxor => "redxor",
    Iff => "iff", Implies => "implies", Eq => "eq", Neq => "neq",
    Sgt => "sgt", Ugt => "ugt", Sgte => "sgte", Ugte => "ugte", Slt => "slt", Ult => "ult", Slte => "slte", Ulte => "ulte",
    And => "and", Nand => "nand", Nor => "nor", Or => "or", Xnor => "xnor", Xor => "xor",
    Rol => "rol", Ror => "ror", Sll => "sll", Sra => "sra", Srl => "srl",
    Add => "add", Mul => "mul", Sdiv => "sdiv", Udiv => "udiv", Smod => "smod", Srem => "srem", Urem => "urem", Sub => "sub",
    Saddo => "saddo", Uaddo => "uaddo", Sdivo => "sdivo", Udivo => "udivo", Smulo => "smulo", Umulo => "umulo", Ssubo => "ssubo", Usubo => "usubo",
    Concat => "concat", Read => "read", Ite => "ite", Write => "write",
}

/// How many fields of each kind a Btor2 operator takes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OpShape {
    pub has_sort: bool,
    pub args: usize,
    pub nums: usize,
    pub variadic: bool,
}

/// One non-sort Btor2 line. Arguments are signed: `-n` negates node `n`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    /// Positive monotonically increasing Btor2 node ID.
    pub id: u32,
    /// Operator kind on this line.
    pub op: Op,
    /// Optional sort ID for typed operators.
    pub sort: Option<u32>,
    /// Signed node ID references (`-n` denotes bitwise negation of node `n`).
    pub args: Vec<i64>,
    /// Literal parameters: constant digits, slice bounds, extension width.
    pub nums: Vec<String>,
    /// Optional trailing symbolic identifier.
    pub symbol: Option<String>,
}

/// A model entry in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// Sort declaration line (`<id> sort ...`).
    Sort {
        /// Positive Btor2 sort ID.
        id: u32,
        /// Declared sort definition.
        sort: Sort,
        /// Optional symbolic name for the sort.
        symbol: Option<String>,
    },
    /// Non-sort operator line.
    Line(Line),
}

/// A word-level transition system in Btor2 form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Model {
    entries: Vec<Entry>,
    index: BTreeMap<u32, usize>,
}

impl Model {
    /// All sort and operator entries in original file order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Largest declared ID in the model, or `None` if empty.
    pub fn last_id(&self) -> Option<u32> {
        self.index.keys().next_back().copied()
    }

    /// Look up a declared [`Sort`] by its Btor2 ID.
    pub fn sort(&self, id: u32) -> Option<Sort> {
        match self.entries.get(*self.index.get(&id)?)? {
            Entry::Sort { sort, .. } => Some(*sort),
            Entry::Line(_) => None,
        }
    }

    /// Look up a non-sort [`Line`] by its Btor2 node ID.
    pub fn line(&self, id: u32) -> Option<&Line> {
        match self.entries.get(*self.index.get(&id)?)? {
            Entry::Line(l) => Some(l),
            Entry::Sort { .. } => None,
        }
    }

    /// Iterate over all non-sort operator lines in file order.
    pub fn lines(&self) -> impl Iterator<Item = &Line> {
        self.entries.iter().filter_map(|e| match e {
            Entry::Line(l) => Some(l),
            _ => None,
        })
    }

    /// Lines with the given operator, in file order.
    pub fn with_op(&self, op: Op) -> impl Iterator<Item = &Line> {
        self.lines().filter(move |l| l.op == op)
    }

    pub(crate) fn push_sort(&mut self, id: u32, sort: Sort, symbol: Option<String>) {
        self.index.insert(id, self.entries.len());
        self.entries.push(Entry::Sort { id, sort, symbol });
    }

    pub(crate) fn push_line(&mut self, line: Line) {
        self.index.insert(line.id, self.entries.len());
        self.entries.push(Entry::Line(line));
    }

    /// Width in bits of a bit-vector sort, or `None` for arrays.
    pub fn width(&self, sort: u32) -> Option<u32> {
        match self.sort(sort)? {
            Sort::BitVec(w) => Some(w),
            Sort::Array { .. } => None,
        }
    }
}
