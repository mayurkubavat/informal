//! `informal-polysec` (`PolySEC`): Computer-algebra (Gröbner-basis over
//! `Z_{2^w}` and exact `GF(2)` linear algebra) datapath SEC engine (RFC-008).

#![warn(missing_docs)]

pub mod aig_sec;
pub mod engine;
pub mod gf2;
pub mod poly;
pub mod sec;

pub use aig_sec::check_aig_word_miter;
pub use engine::{engines, PolySecEngine};
pub use gf2::{check_gf2_equiv, Gf2Expr};
pub use poly::{mod_mask, Monomial, Poly};
pub use sec::{
    check_btor2_miter, check_btor2_miter_until, check_btor2_pair, eval_btor2_combinational,
    AlgebraicDomain, PolyCertificate, PolyCex, PolySecConfig, PolySecResult, PolySecVerdict,
    RewriteStep,
};
