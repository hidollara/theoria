use crate::Cursor;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(pub(super) usize);

/// Unqualified binding names visible where a literal was written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiteralScope(Arc<Scope>);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Scope {
    bindings: HashMap<Box<str>, ValueId>,
    parent: Option<LiteralScope>,
}

impl LiteralScope {
    pub fn binding(&self, name: &str) -> Option<ValueId> {
        std::iter::successors(Some(self), |scope| scope.0.parent.as_ref())
            .find_map(|scope| scope.0.bindings.get(name).copied())
    }

    pub(super) fn child(&self) -> Self {
        Self(Arc::new(Scope {
            bindings: HashMap::new(),
            parent: Some(self.clone()),
        }))
    }

    pub(super) fn bindings(&self) -> &HashMap<Box<str>, ValueId> {
        &self.0.bindings
    }

    pub(super) fn bindings_mut(&mut self) -> &mut HashMap<Box<str>, ValueId> {
        &mut Arc::make_mut(&mut self.0).bindings
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ValueDeclaration {
    pub name: Box<str>,
    pub cursor: Option<Cursor>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ValueReference {
    pub target: ValueId,
    pub cursor: Option<Cursor>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ValueDefinition {
    pub id: ValueId,
    pub references: Vec<ValueReference>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Values {
    declarations: Vec<ValueDeclaration>,
    pub definitions: Vec<ValueDefinition>,
}

impl Values {
    pub(super) fn new(
        declarations: Vec<ValueDeclaration>,
        definitions: Vec<ValueDefinition>,
    ) -> Self {
        Self {
            declarations,
            definitions,
        }
    }

    pub fn declaration(&self, id: ValueId) -> Option<&ValueDeclaration> {
        self.declarations.get(id.0)
    }
}
