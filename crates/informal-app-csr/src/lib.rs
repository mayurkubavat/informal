//! The CSR formal verification app (`check_csr`).
//!
//! `informal-fpv` re-exports [`csr`] as `informal_fpv::csr`.

#![warn(missing_docs)]

pub mod csr;
pub mod ipxact;
pub mod rdl;

use informal_app_conn::conn;
use informal_session::session;
