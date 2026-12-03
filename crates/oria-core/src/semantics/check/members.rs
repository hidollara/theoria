use super::{CheckError, Checker, ExprKind, LocalBinding, TypedExpr, generic::substitute, in_file};
use crate::{
    Cursor,
    semantics::{
        ModuleScope, ResolveError, Type, TypeDeclaration, TypeId, TypeTarget, ValueId, is_exported,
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
    pub(super) native_constructor: Option<Vec<Type>>,
    pub(super) members: Vec<MemberDeclaration>,
    pub(super) definition: Option<CheckedTypeDefinition>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedTypeDefinition {
    pub parameters: Vec<(ValueId, Type)>,
    pub bindings: Vec<LocalBinding>,
}

#[derive(Clone, Copy)]
pub(super) struct TypeBody<'a, 's> {
    pub(super) name: &'a syntax::Identifier,
    pub(super) type_parameters: &'a [syntax::TypeParameter],
    pub(super) constructor: &'a [syntax::Attributed<syntax::Parameter>],
    pub(super) bindings: &'a [syntax::Attributed<syntax::BindingDefinition>],
    pub(super) scope: &'s ModuleScope<'a>,
    pub(super) file: usize,
}

pub(super) enum MemberState<'a, 's> {
    Pending(TypeBody<'a, 's>),
    Inferring(TypeBody<'a, 's>),
    Checked(DeclaredMembers),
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

impl<'a, 's> Checker<'a, 's> {
    pub(super) fn constructor(
        &mut self,
        owner: TypeId,
        type_parameters: &[syntax::TypeParameter],
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        if type_parameters.iter().any(|param| !param.bounds.is_empty()) {
            return Err(CheckError::Unsupported {
                construct: "constructors with contract bounds",
                cursor,
            });
        }
        let parameters = match self.members[owner.0]
            .as_ref()
            .expect("a type has a member state")
        {
            MemberState::Pending(body) | MemberState::Inferring(body)
                if body
                    .constructor
                    .iter()
                    .all(|parameter| parameter.item.ty.is_some()) =>
            {
                self.constructor_parameter_types(*body)
                    .map_err(|error| in_file(error, self.paths.get(body.file).copied()))?
                    .into_iter()
                    .map(|ty| ty.expect("each parameter has an annotation"))
                    .collect()
            }
            _ => {
                self.check_type_definition(owner, cursor)?;
                let Some(MemberState::Checked(checked)) = &self.members[owner.0] else {
                    unreachable!("the constructed type has been checked");
                };
                if let Some(definition) = &checked.definition {
                    definition
                        .parameters
                        .iter()
                        .map(|(_, ty)| ty.clone())
                        .collect()
                } else {
                    checked
                        .native_constructor
                        .clone()
                        .expect("a resolved constructor is declared")
                }
            }
        };
        Ok(TypedExpr {
            ty: Type::Function {
                parameters,
                result: Box::new(Type::Named {
                    target: TypeTarget::Declaration(owner),
                    arguments: (0..type_parameters.len())
                        .map(|index| Type::Named {
                            target: TypeTarget::Parameter(index),
                            arguments: vec![],
                        })
                        .collect(),
                }),
            },
            kind: ExprKind::Constructor(owner),
        })
    }

    pub(super) fn check_type_definition(
        &mut self,
        owner: TypeId,
        cursor: Option<Cursor>,
    ) -> Result<(), CheckError> {
        let state = self.members[owner.0]
            .as_ref()
            .expect("a type has a member state");
        let body = match state {
            MemberState::Checked(_) => return Ok(()),
            MemberState::Inferring(_) => {
                return Err(CheckError::CannotInferCycle {
                    name: self.declarations[owner.0].name.clone(),
                    cursor,
                });
            }
            MemberState::Pending(body) => *body,
        };
        self.members[owner.0] = Some(MemberState::Inferring(body));
        let previous_scope = std::mem::replace(&mut self.scope, body.scope);
        let previous_file = std::mem::replace(&mut self.current_file, body.file);
        let previous_parameters =
            std::mem::replace(&mut self.type_parameters, body.type_parameters);
        let checked = self.check_type_body(body);
        self.scope = previous_scope;
        self.current_file = previous_file;
        self.type_parameters = previous_parameters;
        match checked {
            Ok(members) => {
                self.members[owner.0] = Some(MemberState::Checked(members));
                Ok(())
            }
            Err(error) => {
                self.members[owner.0] = Some(MemberState::Pending(body));
                Err(in_file(error, self.paths.get(body.file).copied()))
            }
        }
    }

    fn constructor_parameter_types(
        &self,
        body: TypeBody<'a, 's>,
    ) -> Result<Vec<Option<Type>>, CheckError> {
        body.constructor
            .iter()
            .map(|parameter| {
                parameter
                    .item
                    .ty
                    .as_ref()
                    .map(|ty| {
                        resolve_type(
                            ty,
                            body.type_parameters,
                            body.scope,
                            self.declarations,
                            self.file_scopes,
                        )
                        .map_err(CheckError::Resolve)
                    })
                    .transpose()
            })
            .collect()
    }

    fn check_type_body(&mut self, body: TypeBody<'a, 's>) -> Result<DeclaredMembers, CheckError> {
        let parameters: Vec<_> = body
            .constructor
            .iter()
            .map(|parameter| self.local_id(&parameter.item.name))
            .collect();
        let mut parameter_types = self.constructor_parameter_types(body)?;
        let (_, bindings) = self.check_parameter_scope(
            body.constructor,
            &parameters,
            &mut parameter_types,
            |checker| checker.with_local_bindings(body.bindings, |_| Ok(())),
        )?;
        let members = body
            .bindings
            .iter()
            .zip(&bindings)
            .map(|(item, binding)| MemberDeclaration {
                name: item.item.name.as_str().into(),
                type_parameter_count: 0,
                ty: binding.expr.ty.clone(),
                exported: is_exported(item),
                has_bounds: false,
            })
            .collect();
        let parameters = parameters
            .into_iter()
            .zip(
                parameter_types
                    .into_iter()
                    .map(|ty| ty.expect("each constructor parameter has a type")),
            )
            .collect();
        Ok(DeclaredMembers {
            file: body.file,
            native_constructor: None,
            members,
            definition: Some(CheckedTypeDefinition {
                parameters,
                bindings,
            }),
        })
    }

    pub(super) fn infer_member(
        &mut self,
        base: &'a syntax::Expr,
        name: &syntax::NameReference,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let base = self.infer_expr(base, None, cursor)?;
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
            return Err(CheckError::UnknownMember {
                owner: self.describe(&base.ty),
                name: name.name.as_str().into(),
                cursor,
            });
        };
        self.check_type_definition(*owner, cursor)?;
        let Some(MemberState::Checked(declared)) = &self.members[owner.0] else {
            unreachable!("the receiver's type has been checked");
        };
        let (index, declaration) = declared
            .members
            .iter()
            .enumerate()
            .find(|(_, member)| member.name.as_ref() == name.name.as_str())
            .ok_or_else(|| CheckError::UnknownMember {
                owner: self.describe(&base.ty),
                name: name.name.as_str().into(),
                cursor,
            })?;
        let owner_name = self.declarations[owner.0].name.as_ref();
        let in_declaring_module = self
            .scope
            .types
            .get(owner_name)
            .is_some_and(|entry| entry.target == *owner);
        if !in_declaring_module && !declaration.exported {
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
            .map(|ty| self.resolve_annotation(ty))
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
    fn a_type_body_keeps_parameter_and_member_references() {
        let module = parse_from_str(
            "type Width: {}
             type Panel = [width: Width] {
                 canvas = result
                 result = width
             }
             panel: Panel
             value = panel.canvas",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let owner = TypeId(1);
        let definition = checked.type_definition(owner).unwrap();
        let [(width, ty)] = definition.parameters.as_slice() else {
            panic!("expected one constructor parameter");
        };
        assert_eq!(ty, &named(0));
        let [canvas, result] = definition.bindings.as_slice() else {
            panic!("expected two member bindings");
        };
        assert_eq!(canvas.expr.kind, ExprKind::Reference(result.id));
        assert_eq!(result.expr.kind, ExprKind::Reference(*width));
        assert_eq!(checked.bindings[1].ty(), &named(0));
    }

    #[test]
    fn members_require_export_outside_their_declaring_module() {
        let source = "module ui {
            type Width: {}
            type Panel: { width: Width, @export visible: Width }
            @export panel: Panel
            local = panel.width
        }";
        let exported = parse_from_str(&format!("{source} visible = ui.panel.visible")).unwrap();
        assert!(check_bindings(&exported).is_ok());

        let private = parse_from_str(&format!("{source} width = ui.panel.width")).unwrap();
        assert!(matches!(
            check_bindings(&private),
            Err(CheckError::Resolve(ResolveError::PrivateName { name, .. }))
                if name.as_ref() == "width"
        ));
    }

    #[test]
    fn a_constructor_parameter_is_inferred_from_member_bindings() {
        let module = parse_from_str(
            "type Width: {}
             measure: [Width] Width
             type Panel = [input] { width = measure(input) }",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let definition = checked.type_definition(TypeId(1)).unwrap();
        assert_eq!(definition.parameters[0].1, named(0));
        assert_eq!(definition.bindings[0].expr.ty, named(0));
    }

    #[test]
    fn a_defined_member_uses_type_arguments_from_its_receiver() {
        let module = parse_from_str(
            "type Width: {}
             type Box<T> = [input: T] { item = input: T }
             box: Box<Width>
             value = box.item",
        )
        .unwrap();
        assert_eq!(check_bindings(&module).unwrap().bindings[1].ty(), &named(0));
    }

    #[test]
    fn a_type_body_can_access_a_member_defined_later() {
        let module = parse_from_str(
            "type Width: {}
             type Panel = [] { width = size.value }
             type Size = [width: Width] { value = width }
             size: Size
             panel: Panel
             value = panel.width",
        )
        .unwrap();
        assert_eq!(check_bindings(&module).unwrap().bindings[2].ty(), &named(0));
    }

    #[test]
    fn a_constructor_call_keeps_the_constructed_type_and_its_arguments() {
        use crate::semantics::CheckedBinding;

        let module = parse_from_str(
            "type Width: {}
             measure: [Width] Width
             type Panel = [input] { width = measure(input) }
             width: Width
             panel = Panel(width)
             value = panel.width",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let panel = TypeId(1);
        assert_eq!(
            checked.bindings[2],
            CheckedBinding {
                name: "panel".into(),
                body: CheckedBindingBody::Definition(TypedExpr {
                    ty: named(1),
                    kind: ExprKind::Call {
                        callee: Box::new(TypedExpr {
                            ty: Type::Function {
                                parameters: vec![named(0)],
                                result: Box::new(named(1)),
                            },
                            kind: ExprKind::Constructor(panel),
                        }),
                        type_arguments: vec![],
                        arguments: vec![TypedExpr {
                            ty: named(0),
                            kind: ExprKind::Reference(ValueId(1)),
                        }],
                    },
                }),
            },
        );
        assert_eq!(checked.bindings[3].ty(), &named(0));
    }

    #[test]
    fn a_constructor_type_argument_can_come_from_the_argument_result_or_reference() {
        let module = parse_from_str(
            "type Width: [] {}
             type Box<T> = [item: T] { value = item }
             type Empty<T>: [] {}
             inferred = Box(Width())
             explicit = Box<Width>(Width())
             expected = Empty(): Empty<Width>",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let box_of_width = Type::Named {
            target: TypeTarget::Declaration(TypeId(1)),
            arguments: vec![named(0)],
        };
        assert_eq!(checked.bindings[0].ty(), &box_of_width);
        assert_eq!(checked.bindings[1].ty(), &box_of_width);
        assert_eq!(
            checked.bindings[2].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(2)),
                arguments: vec![named(0)],
            }
        );
    }

    #[test]
    fn a_constructor_call_checks_its_argument_type() {
        let prefix = "type Width: {}\ntype Height: [] {}\ntype Panel: [Width] {}\npanel = Panel(";
        let module = parse_from_str(&format!("{prefix}Height())")).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::TypeMismatch {
                expected: "Width".into(),
                actual: "Height".into(),
                cursor: Some(Cursor::default().advanced(prefix.chars())),
            }),
        );
    }

    #[test]
    fn a_native_type_without_constructor_arguments_declared_has_no_constructor() {
        let prefix = "type Width: {}\nwidth = ";
        let module = parse_from_str(&format!("{prefix}Width()")).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::Resolve(ResolveError::UnknownValue {
                name: "Width".into(),
                cursor: Some(Cursor::default().advanced(prefix.chars())),
            })),
        );
    }

    #[test]
    fn an_annotated_constructor_signature_is_available_in_its_own_body() {
        let module = parse_from_str(
            "type Width: {}
             type Panel = [width: Width] { make = [other: Width] Panel(other) }",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(
            checked.type_definition(TypeId(1)).unwrap().bindings[0]
                .expr
                .ty,
            Type::Function {
                parameters: vec![named(0)],
                result: Box::new(named(1)),
            },
        );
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
