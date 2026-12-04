use super::resolve::definitions::{register_declarations, resolve_definitions};
use super::typed::{
    CheckedBinding, CheckedBindingBody, CheckedMembers, CheckedTypeDefinition, MemberDeclaration,
    MemberId,
};
use super::typing::{TypedDefinitions, type_definitions};
use super::{CheckError, CheckWarning, TypeDeclaration, TypeId, ValueId};
use crate::syntax;

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedLibrary {
    declarations: Vec<TypeDeclaration>,
    members: Vec<Option<CheckedMembers>>,
    pub bindings: Vec<CheckedBinding>,
    pub warnings: Vec<CheckWarning>,
}

/// Check a library from its root module and report independent errors.
pub fn check_library(root: &syntax::Module) -> Result<CheckedLibrary, Vec<CheckError>> {
    let (declarations, errors) = register_declarations(root);
    let definitions = resolve_definitions(root, &declarations, errors);
    let TypedDefinitions { bindings, members } = type_definitions(definitions)?;

    let mut warnings = Vec::new();
    for binding in &bindings {
        if let CheckedBindingBody::Definition(expr) = &binding.body {
            expr.collect_warnings(&mut warnings);
        }
    }
    for members in members.iter().flatten() {
        if let Some(definition) = &members.definition {
            for binding in &definition.bindings {
                binding.expr.collect_warnings(&mut warnings);
            }
        }
    }

    Ok(CheckedLibrary {
        declarations: declarations.types,
        members,
        bindings,
        warnings,
    })
}

impl CheckedLibrary {
    pub fn binding(&self, id: ValueId) -> Option<&CheckedBinding> {
        self.bindings.get(id.0)
    }

    pub fn type_declaration(&self, id: TypeId) -> Option<&TypeDeclaration> {
        self.declarations.get(id.0)
    }

    pub fn member_declaration(&self, id: MemberId) -> Option<&MemberDeclaration> {
        self.members
            .get(id.owner.0)?
            .as_ref()?
            .members
            .get(id.index)
    }

    pub fn type_definition(&self, id: TypeId) -> Option<&CheckedTypeDefinition> {
        self.members.get(id.0)?.as_ref()?.definition.as_ref()
    }
}
