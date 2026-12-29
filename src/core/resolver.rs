use crate::core::package::{parse_package_spec, Package};
use crate::core::registry::Registry;
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};

/// Resolves a package spec (name or name@version) and its dependencies into a build order.
pub fn resolve(
    registry: &Registry,
    spec: &str,
    installed: &HashSet<String>,
) -> Result<Vec<Package>> {
    let mut result = Vec::new();
    let mut visited = HashSet::new();
    let mut stack = HashSet::new();
    resolve_recursive(
        registry,
        spec,
        installed,
        &mut result,
        &mut visited,
        &mut stack,
    )?;
    Ok(result)
}

fn resolve_recursive(
    registry: &Registry,
    spec: &str,
    installed: &HashSet<String>,
    result: &mut Vec<Package>,
    visited: &mut HashSet<String>,
    stack: &mut HashSet<String>,
) -> Result<()> {
    let (name, _) = parse_package_spec(spec);
    if stack.contains(&name) {
        return Err(anyhow!("Circular dependency detected involving: {}", name));
    }
    if visited.contains(&name) {
        return Ok(());
    }
    visited.insert(name.clone());
    stack.insert(name.clone());

    let pkg = registry
        .get(spec)
        .ok_or_else(|| registry.not_found(spec))?
        .clone();

    for dep in pkg.dependencies.iter().chain(pkg.build_dependencies.iter()) {
        if installed.contains(dep) || result.iter().any(|p| p.name == *dep) {
            continue;
        }
        resolve_recursive(registry, dep, installed, result, visited, stack)?;
    }

    stack.remove(&name);

    if !installed.contains(&pkg.name) && !result.iter().any(|p| p.name == pkg.name) {
        result.push(pkg);
    }
    Ok(())
}

/// The packages `pkg` depends on, without the version a definition may ask for.
fn dependency_names(pkg: &Package) -> impl Iterator<Item = String> + '_ {
    pkg.dependencies
        .iter()
        .chain(&pkg.build_dependencies)
        .map(|spec| parse_package_spec(spec).0)
}

/// Returns packages in topological build order (dependencies before dependents).
pub fn get_build_order(packages: &[Package]) -> Vec<Package> {
    let name_to_pkg: HashMap<String, &Package> =
        packages.iter().map(|p| (p.name.clone(), p)).collect();
    let mut in_degree: HashMap<String, usize> =
        name_to_pkg.keys().map(|n| (n.clone(), 0)).collect();

    for pkg in packages {
        // Deduplicate: a dep listed in both `dependencies` and `build_dependencies` would
        // otherwise count twice while the drain loop below only decrements once, stranding
        // the package at a non-zero in-degree and pushing it into the unordered tail.
        let deps: HashSet<String> = dependency_names(pkg)
            .filter(|d| *d != pkg.name && name_to_pkg.contains_key(d))
            .collect();
        // infallible: every pkg.name is a key of in_degree (built from the same slice)
        *in_degree.get_mut(&pkg.name).unwrap() += deps.len();
    }

    let mut queue: Vec<String> = in_degree
        .iter()
        .filter(|(_, &d)| d == 0)
        .map(|(n, _)| n.clone())
        .collect();
    let mut order = Vec::new();

    while let Some(name) = queue.pop() {
        if let Some(&pkg) = name_to_pkg.get(&name) {
            order.push(pkg.clone());
        }
        for pkg in packages {
            if dependency_names(pkg).any(|d| d == name) {
                if let Some(d) = in_degree.get_mut(&pkg.name) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        queue.push(pkg.name.clone());
                    }
                }
            }
        }
    }

    for pkg in packages {
        if !order.iter().any(|p| p.name == pkg.name) {
            order.push(pkg.clone());
        }
    }

    order
}
