//! Finds names in a pact that nothing defines.
//!
//! [`parse_pact`](super::parse_pact) only checks syntax. This is what `pact check` and
//! `pact check-dir` add to it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::pact::{
    parse_pact_file, InterfaceAlias, PactExport, PactFileError, PactInterface, PactUse, Position,
};
use crate::transform::TransformRegistry;

/// A name that isn't defined, or is used with the wrong number of type arguments.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NameError {
    /// The file, if the interface was parsed from one.
    pub file: Option<PathBuf>,
    pub position: Position,
    pub message: String,
}

impl std::fmt::Display for NameError {
    /// `FILE:LINE:COLUMN: message`
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{}:", file.display())?;
        }
        write!(f, "{}: {}", self.position, self.message)
    }
}

impl std::error::Error for NameError {}

/// Check an interface, or a directory of them
/// ([`parse_pact_dir`](super::parse_pact_dir)), with everything nested in it.
///
/// A type can be named where it is in scope: in the interface that defines it, those
/// nested in that one, and those that `use` it. `use` finds any interface in `root`,
/// the nearest first.
pub fn check_names(root: &PactInterface) -> Vec<NameError> {
    check(root, &[])
}

/// Check a file. `use` also finds `NAME.pact` in the same directory.
///
/// Fails only if one of those can't be read or parsed.
pub fn check_file_names(
    interface: &PactInterface,
    file: &Path,
) -> Result<Vec<NameError>, PactFileError> {
    let mut wanted = Vec::new();
    used_interfaces(interface, &mut wanted);
    let mut beside = Vec::new();
    for name in wanted {
        let path = file.with_file_name(format!("{name}.pact"));
        if find_in(interface, name).is_none() && path.is_file() {
            beside.push(parse_pact_file(path)?);
        }
    }
    Ok(check(interface, &beside))
}

fn check(root: &PactInterface, beside: &[PactInterface]) -> Vec<NameError> {
    let mut checker = Checker {
        beside,
        transforms: TransformRegistry::with_builtins(),
        errors: Vec::new(),
    };
    checker.interface(root, &[], None, &HashMap::new());
    checker.errors.sort();
    checker.errors
}

/// The interfaces that `interface` and those in it name in a `use` or an alias.
fn used_interfaces<'a>(interface: &'a PactInterface, found: &mut Vec<&'a str>) {
    let uses = interface
        .uses
        .iter()
        .map(|u| match u.transform_args.first() {
            Some(base) => base,
            None => &u.interface,
        });
    let aliases = interface.aliases.iter().filter_map(|a| a.args.first());
    for name in uses.chain(aliases) {
        if !found.contains(&name.as_str()) {
            found.push(name);
        }
    }
    for child in &interface.children {
        used_interfaces(child, found);
    }
}

/// `interface`, or one nested in it, by name.
fn find_in<'a>(interface: &'a PactInterface, name: &str) -> Option<&'a PactInterface> {
    if interface.name == name {
        return Some(interface);
    }
    interface.children.iter().find_map(|c| find_in(c, name))
}

/// The types an interface defines, with how many type arguments each takes.
fn types_of(interface: &PactInterface) -> impl Iterator<Item = (&str, usize)> {
    let exported = interface.exports.iter().filter_map(|export| match export {
        PactExport::Type(typedef) => Some(typedef),
        PactExport::Function(_) => None,
    });
    let defined = interface.types.iter().chain(exported);
    defined.map(|t| (t.name(), t.type_params().len()))
}

/// The names in scope, with how many type arguments each takes. `None` for one that a
/// `use` failed to find: that is reported there, not again wherever it is used.
type Scope = HashMap<String, Option<usize>>;

struct Checker<'a> {
    beside: &'a [PactInterface],
    transforms: TransformRegistry,
    errors: Vec<NameError>,
}

impl Checker<'_> {
    /// `outer` are the interfaces around this one, from the outside in, and `scope` is
    /// what they define.
    fn interface(
        &mut self,
        interface: &PactInterface,
        outer: &[&PactInterface],
        file: Option<&PathBuf>,
        scope: &Scope,
    ) {
        let file = interface.source.as_ref().or(file);
        let around = [outer, &[interface]].concat();
        let mut scope = scope.clone();
        let mut errors: Vec<(Position, String)> = Vec::new();

        // Whether some `use` failed that might have defined any name.
        let mut incomplete = false;
        for used in &interface.uses {
            match self.used_types(used, &around) {
                Ok(types) if used.items.is_empty() => {
                    scope.extend(types.into_iter().map(|(name, n)| (name, Some(n))));
                }
                Ok(types) => {
                    for item in &used.items {
                        let found = types.get(item).copied();
                        if found.is_none() {
                            let from = match used.transform_args.first() {
                                Some(base) => format!("{}({base})", used.interface),
                                None => used.interface.clone(),
                            };
                            let message = format!("interface `{from}` has no type `{item}`");
                            errors.push((used.position, message));
                        }
                        scope.insert(item.clone(), found);
                    }
                }
                Err(message) => {
                    errors.push((used.position, message));
                    incomplete |= used.items.is_empty();
                    scope.extend(used.items.iter().map(|item| (item.clone(), None)));
                }
            }
        }
        for alias in &interface.aliases {
            if let Err(message) = self.aliased(alias, &around) {
                errors.push((alias.position, message));
            }
        }

        let own = types_of(interface).map(|(name, n)| (name.to_string(), Some(n)));
        scope.extend(own);
        let params = interface.type_params.iter();
        scope.extend(params.map(|p| (p.name.clone(), Some(0))));

        for used in &interface.type_names {
            let name = &used.name;
            let expected = if used.type_params.contains(name) {
                Some(0)
            } else {
                match scope.get(name) {
                    Some(Some(n)) => Some(*n),
                    Some(None) => None,
                    None if incomplete => None,
                    None => {
                        errors.push((used.position, format!("unknown type `{name}`")));
                        None
                    }
                }
            };
            if let Some(expected) = expected.filter(|n| *n != used.args) {
                let s = if expected == 1 { "" } else { "s" };
                let message = format!(
                    "type `{name}` takes {expected} type argument{s}, got {}",
                    used.args
                );
                errors.push((used.position, message));
            }
        }

        // Each error once, though `use x.{a, a}` finds it twice.
        let mut seen = HashSet::new();
        errors.retain(|error| seen.insert(error.clone()));
        self.errors
            .extend(errors.into_iter().map(|(position, message)| NameError {
                file: file.cloned(),
                position,
                message,
            }));

        for child in &interface.children {
            self.interface(child, &around, file, &scope);
        }
    }

    /// The types a `use` can take from what it names.
    fn used_types(
        &self,
        used: &PactUse,
        around: &[&PactInterface],
    ) -> Result<HashMap<String, usize>, String> {
        let transformed;
        let interface = match used.transform_args.first() {
            Some(base) => {
                transformed = self.transformed(&used.interface, base, around)?;
                &transformed
            }
            None => self.find(&used.interface, around)?,
        };
        let types = types_of(interface);
        Ok(types.map(|(name, n)| (name.to_string(), n)).collect())
    }

    fn aliased(&self, alias: &InterfaceAlias, around: &[&PactInterface]) -> Result<(), String> {
        let base = alias
            .args
            .first()
            .ok_or_else(|| format!("transform `{}` needs an interface", alias.transform))?;
        self.transformed(&alias.transform, base, around).map(|_| ())
    }

    fn transformed(
        &self,
        transform: &str,
        base: &str,
        around: &[&PactInterface],
    ) -> Result<PactInterface, String> {
        let found = self
            .transforms
            .get(transform)
            .ok_or_else(|| format!("unknown transform `{transform}`"))?;
        Ok(found.transform(self.find(base, around)?))
    }

    /// Find an interface by name, the nearest first.
    fn find<'b>(
        &'b self,
        name: &str,
        around: &[&'b PactInterface],
    ) -> Result<&'b PactInterface, String> {
        let near = around.iter().rev().find_map(|i| find_in(i, name));
        near.or_else(|| self.beside.iter().find_map(|i| find_in(i, name)))
            .ok_or_else(|| format!("unknown interface `{name}`"))
    }
}
