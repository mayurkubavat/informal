//! Registration table binding all `::upf::*` Rust command handlers into the Tcl interpreter.

use std::cell::RefCell;
use std::rc::Rc;

use informal_tcl::{Interp, Value};

use crate::ir::UpfLoc;

use super::eval::{UpfError, UpfEvalState};
use super::{cmds_domain_pst, cmds_iso_ls, cmds_ret_psw_port, cmds_supply, finder};

pub(super) fn register_upf_builtins(
    interp: &Interp,
    state: &Rc<RefCell<UpfEvalState>>,
) -> Result<(), UpfError> {
    register_cmd(
        interp,
        state,
        "::upf::upf_version",
        cmds_ret_psw_port::cmd_upf_version,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_design_top",
        cmds_ret_psw_port::cmd_set_design_top,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_scope",
        cmds_ret_psw_port::cmd_set_scope,
    );
    register_cmd(
        interp,
        state,
        "::upf::upf_create_implicit_supply_sets",
        cmds_supply::cmd_implicit_supply_sets,
    );
    register_cmd(
        interp,
        state,
        "::upf::create_supply_port",
        cmds_supply::cmd_create_supply_port,
    );
    register_cmd(
        interp,
        state,
        "::upf::create_supply_net",
        cmds_supply::cmd_create_supply_net,
    );
    register_cmd(
        interp,
        state,
        "::upf::connect_supply_net",
        cmds_supply::cmd_connect_supply_net,
    );
    register_cmd(
        interp,
        state,
        "::upf::create_supply_set",
        cmds_supply::cmd_create_supply_set,
    );
    register_cmd(
        interp,
        state,
        "::upf::associate_supply_set",
        cmds_supply::cmd_associate_supply_set,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_domain_supply_net",
        cmds_supply::cmd_set_domain_supply_net,
    );
    register_cmd(
        interp,
        state,
        "::upf::create_power_domain",
        cmds_domain_pst::cmd_create_power_domain,
    );
    register_cmd(
        interp,
        state,
        "::upf::add_power_state",
        cmds_domain_pst::cmd_add_power_state,
    );
    register_cmd(
        interp,
        state,
        "::upf::add_port_state",
        cmds_domain_pst::cmd_add_port_state,
    );
    register_cmd(
        interp,
        state,
        "::upf::create_pst",
        cmds_domain_pst::cmd_create_pst,
    );
    register_cmd(
        interp,
        state,
        "::upf::add_pst_state",
        cmds_domain_pst::cmd_add_pst_state,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_isolation",
        cmds_iso_ls::cmd_set_isolation,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_isolation_control",
        cmds_iso_ls::cmd_set_isolation_control,
    );
    register_cmd(
        interp,
        state,
        "::upf::map_isolation_cell",
        cmds_iso_ls::cmd_map_isolation_cell,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_level_shifter",
        cmds_iso_ls::cmd_set_level_shifter,
    );
    register_cmd(
        interp,
        state,
        "::upf::map_level_shifter_cell",
        cmds_iso_ls::cmd_map_level_shifter_cell,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_retention",
        cmds_ret_psw_port::cmd_set_retention,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_retention_control",
        cmds_ret_psw_port::cmd_set_retention_control,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_retention_elements",
        cmds_ret_psw_port::cmd_set_retention_elements,
    );
    register_cmd(
        interp,
        state,
        "::upf::map_retention_cell",
        cmds_ret_psw_port::cmd_map_retention_cell,
    );
    register_cmd(
        interp,
        state,
        "::upf::create_power_switch",
        cmds_supply::cmd_create_power_switch,
    );
    register_cmd(
        interp,
        state,
        "::upf::map_power_switch",
        cmds_supply::cmd_map_power_switch,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_port_attributes",
        cmds_ret_psw_port::cmd_set_port_attributes,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_repeater",
        cmds_ret_psw_port::cmd_set_repeater,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_equivalent",
        cmds_supply::cmd_set_equivalent,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_design_attributes",
        cmds_ret_psw_port::cmd_set_design_attributes,
    );
    register_cmd(
        interp,
        state,
        "::upf::use_interface_cell",
        cmds_ret_psw_port::cmd_use_interface_cell,
    );
    register_cmd(
        interp,
        state,
        "::upf::sim_corruption_control",
        cmds_ret_psw_port::cmd_sim_corruption_control,
    );
    register_cmd(
        interp,
        state,
        "::upf::set_inrush_limit",
        cmds_supply::cmd_set_inrush_limit,
    );
    register_cmd(
        interp,
        state,
        "::upf::find_objects",
        finder::cmd_find_objects,
    );

    interp
        .eval("namespace eval ::upf { namespace export * }")
        .map_err(|e| UpfError::Tcl {
            message: e.message,
            info: e.info,
        })?;
    Ok(())
}

pub(super) fn register_cmd<F>(interp: &Interp, state: &Rc<RefCell<UpfEvalState>>, name: &str, f: F)
where
    F: Fn(&mut UpfEvalState, &[String], Option<UpfLoc>) -> Result<Value, String> + 'static,
{
    let st = state.clone();
    interp.register(
        name,
        Box::new(move |args| {
            let loc = UpfLoc::from_tcl();
            let mut s = st
                .try_borrow_mut()
                .map_err(|_| "UPF interpreter state busy".to_string())?;
            f(&mut s, args, loc)
        }),
    );
}
