//! Compiles a notebook's Python cells with metor-lang.
//!
//! The cells are one module, read from top to bottom, so a cell can use what another defines.
//! They are compiled but not run yet.

use std::collections::HashMap;

use metor_lang::Compiler;
use metor_lang::manifest::System;

use crate::document::CellId;

const MODULE: &str = "notebook";

/// An error, placed in the cell that has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellError {
    /// From 1, within the cell.
    pub line: usize,
    /// From 1, in bytes.
    pub column: usize,
    pub message: String,
}

/// What compiling found in one cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    pub errors: Vec<CellError>,
    /// A line for each system the cell defines, such as `detumble(sensors: Sensors) -> MtqCmd`.
    /// Empty while any cell has an error.
    pub systems: Vec<String>,
}

/// The compiler, kept between edits so that only what changed is compiled again.
#[derive(Default)]
pub struct Python {
    compiler: Compiler,
}

impl Python {
    /// Compiles `cells`, in notebook order.
    pub fn check(&mut self, cells: &[(CellId, &str)]) -> HashMap<CellId, Checked> {
        let mut checked: HashMap<CellId, Checked> = cells
            .iter()
            .map(|(id, _)| (*id, Checked::default()))
            .collect();
        let mut source = String::new();
        // Each cell with the line it starts on, from 0.
        let mut starts = Vec::new();
        let mut line = 0;
        for (id, text) in cells {
            starts.push((*id, line));
            source.push_str(text);
            source.push('\n');
            line += text.matches('\n').count() + 1;
        }
        self.compiler.set_file(MODULE, source);

        match self.compiler.compile_systems() {
            Ok(module) => {
                for system in &module.manifest.systems {
                    let define = format!("def {}(", system.name);
                    let home = cells.iter().find(|(_, text)| text.contains(&define));
                    if let Some(cell) = home.and_then(|(id, _)| checked.get_mut(id)) {
                        cell.systems.push(signature(system));
                    }
                }
            }
            Err(errors) => {
                for error in errors {
                    let line = (error.line as usize).saturating_sub(1);
                    let home = starts.iter().rev().find(|(_, start)| *start <= line);
                    let Some((id, start)) = home else { continue };
                    if let Some(cell) = checked.get_mut(id) {
                        cell.errors.push(CellError {
                            line: line - start + 1,
                            column: error.column as usize,
                            message: error.message,
                        });
                    }
                }
            }
        }
        checked
    }
}

fn signature(system: &System) -> String {
    let inputs: Vec<String> = system
        .inputs
        .iter()
        .map(|input| {
            let optional = if input.required { "" } else { " | None" };
            format!("{}: {}{optional}", input.name, input.frame.name)
        })
        .collect();
    let output = system.output.as_ref().map_or("None", |frame| &frame.name);
    format!("{}({}) -> {output}", system.name, inputs.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAMES: &str =
        "class Rate(Frame):\n    omega: Vec3\n\n\nclass Speed(Frame):\n    value: f64\n";
    const SYSTEM: &str = "@system\ndef speed(ctx: Ctx, *, rate: Rate) -> Speed:\n    return Speed(value=norm(rate.omega))\n";

    #[test]
    fn a_cell_uses_what_another_defines() {
        let (frames, system) = (CellId::random(), CellId::random());
        let checked = Python::default().check(&[(frames, FRAMES), (system, SYSTEM)]);
        assert_eq!(checked[&frames], Checked::default());
        assert_eq!(checked[&system].errors, []);
        assert_eq!(checked[&system].systems, ["speed(rate: Rate) -> Speed"]);
    }

    #[test]
    fn an_error_lands_in_its_cell_and_goes_when_fixed() {
        let (frames, system) = (CellId::random(), CellId::random());
        let mut python = Python::default();
        let broken = SYSTEM.replace("rate.omega", "rate.missing");
        let checked = python.check(&[(frames, FRAMES), (system, &broken)]);
        assert_eq!(checked[&frames].errors, []);
        assert_eq!(checked[&system].errors[0].line, 3, "{checked:?}");
        let checked = python.check(&[(frames, FRAMES), (system, SYSTEM)]);
        assert_eq!(checked[&system].errors, []);
    }
}
