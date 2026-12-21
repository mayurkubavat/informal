//! The bus protocol app (`check_protocol`). `informal-fpv` re-exports it
//! as `informal_fpv::protocol`.

#![warn(missing_docs)]

pub mod protocol;

use informal_app_conn::conn;
use informal_session::session;
