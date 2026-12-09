use crate::Cursor;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(pub(super) usize);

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
