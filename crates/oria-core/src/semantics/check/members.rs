use super::{CheckError, Checker, ExprKind, TypedExpr, generic::substitute};
use crate::{
    Cursor,
    semantics::{
        ModuleScope, ResolveError, Type, TypeDeclaration, TypeId, TypeTarget, is_exported,
        resolve_type, resolve_type_with,
    },
    syntax,
};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberId {
    pub(super) owner: TypeId,
    pub(super) index: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct MemberDeclaration {
    pub name: Box<str>,
    pub type_parameter_count: usize,
    pub ty: Type,
    exported: bool,
    has_bounds: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct DeclaredMembers {
    pub(super) file: usize,
    pub(super) members: Vec<MemberDeclaration>,
}

pub(super) fn collect_members(
    owner_parameters: &[syntax::TypeParameter],
    members: &[syntax::Attributed<syntax::TypeMember>],
    scope: &ModuleScope<'_>,
    files: &[ModuleScope<'_>],
    declarations: &[TypeDeclaration],
) -> Result<Vec<MemberDeclaration>, ResolveError> {
    let mut names = HashSet::new();
    members
        .iter()
        .map(|member| {
            let name = &member.item.name;
            if !names.insert(name.as_str()) {
                return Err(ResolveError::DuplicateMember {
                    name: name.as_str().into(),
                    cursor: name.cursor,
                });
            }
            let parameters = member.item.parameters.as_deref().unwrap_or_default();
            let lookup = |name: &str| {
                parameters
                    .iter()
                    .position(|parameter| parameter.name.as_str() == name)
                    .map(|index| owner_parameters.len() + index)
                    .or_else(|| {
                        owner_parameters
                            .iter()
                            .position(|parameter| parameter.name.as_str() == name)
                    })
            };
            Ok(MemberDeclaration {
                name: name.as_str().into(),
                type_parameter_count: parameters.len(),
                ty: resolve_type_with(&member.item.ty, &lookup, scope, declarations, files)?,
                exported: is_exported(member),
                has_bounds: parameters
                    .iter()
                    .any(|parameter| !parameter.bounds.is_empty()),
            })
        })
        .collect()
}

impl<'a> Checker<'a, '_> {
    pub(super) fn infer_member(
        &mut self,
        base: &'a syntax::Expr,
        name: &syntax::NameReference,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let base = self.infer_expr(base, None, cursor)?;
        let unknown_member = || CheckError::UnknownMember {
            owner: self.describe(&base.ty),
            name: name.name.as_str().into(),
            cursor,
        };
        let Type::Named {
            target: TypeTarget::Declaration(owner),
            arguments: owner_arguments,
        } = &base.ty
        else {
            if matches!(base.ty, Type::Union(_)) {
                return Err(CheckError::Unsupported {
                    construct: "members of union values",
                    cursor,
                });
            }
            return Err(unknown_member());
        };
        let Some(declared) = &self.members[owner.0] else {
            return Err(CheckError::Unsupported {
                construct: "members from type definition bodies",
                cursor,
            });
        };
        let (index, declaration) = declared
            .members
            .iter()
            .enumerate()
            .find(|(_, member)| member.name.as_ref() == name.name.as_str())
            .ok_or_else(unknown_member)?;
        if self.current_file != declared.file && !declaration.exported {
            return Err(CheckError::Resolve(ResolveError::PrivateName {
                name: name.name.as_str().into(),
                cursor,
            }));
        }
        if declaration.has_bounds {
            return Err(CheckError::Unsupported {
                construct: "members with contract bounds",
                cursor,
            });
        }
        let arguments = name.type_arguments.as_deref().unwrap_or_default();
        if arguments.len() != declaration.type_parameter_count {
            return Err(CheckError::Resolve(ResolveError::TypeArgumentCount {
                name: name.name.as_str().into(),
                expected: declaration.type_parameter_count,
                actual: arguments.len(),
                cursor,
            }));
        }
        let type_arguments = arguments
            .iter()
            .map(|ty| {
                resolve_type(ty, &[], self.scope, self.declarations, self.file_scopes)
                    .map_err(CheckError::Resolve)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let substitutions: Vec<_> = owner_arguments
            .iter()
            .chain(&type_arguments)
            .cloned()
            .collect();
        let ty = substitute(&declaration.ty, &substitutions);
        let member = MemberId {
            owner: *owner,
            index,
        };
        Ok(TypedExpr {
            ty,
            kind: ExprKind::Member {
                base: Box::new(base),
                member,
                type_arguments,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{CheckedBindingBody, check_bindings},
    };

    fn named(index: usize) -> Type {
        Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        }
    }

    #[test]
    fn a_member_reference_keeps_its_receiver_and_declaration() {
        let module = parse_from_str(
            "type Width: {}
             type Box<T>: { item: T }
             box: Box<Width>
             value = box.item",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let id = MemberId {
            owner: TypeId(1),
            index: 0,
        };
        assert_eq!(
            checked.bindings[1].body,
            CheckedBindingBody::Definition(TypedExpr {
                ty: named(0),
                kind: ExprKind::Member {
                    base: Box::new(TypedExpr {
                        ty: Type::Named {
                            target: TypeTarget::Declaration(TypeId(1)),
                            arguments: vec![named(0)],
                        },
                        kind: ExprKind::Reference(crate::semantics::ValueId(0)),
                    }),
                    member: id,
                    type_arguments: vec![],
                },
            })
        );
        assert_eq!(
            checked.member_declaration(id).unwrap().name.as_ref(),
            "item"
        );
    }

    #[test]
    fn a_member_signature_uses_type_arguments_from_the_receiver_and_the_member() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             type Box<T>: { convert<U>: [U] T }
             box: Box<Width>
             height: Height
             value = box.convert<Height>(height)",
        )
        .unwrap();
        assert_eq!(check_bindings(&module).unwrap().bindings[2].ty(), &named(0));
    }

    #[test]
    fn an_unknown_member_is_reported_at_its_name() {
        let prefix = "type Box: {}\nbox: Box\nvalue = box.";
        let module = parse_from_str(&format!("{prefix}missing")).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::UnknownMember {
                owner: "Box".into(),
                name: "missing".into(),
                cursor: Some(Cursor::default().advanced(prefix.chars())),
            })
        );
    }
}
