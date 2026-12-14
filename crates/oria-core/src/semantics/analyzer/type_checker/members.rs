use super::super::name_resolver::TypeBody;
use super::constraints::ApplicationTypes;
use super::definitions::DefinitionResult;
use super::{
    CheckError, Definition, ExprKind, TypeChecker, TypedExpr,
    generic::{CallTypeParameters, substitute},
};
use crate::semantics::library::{CheckedMembers, MemberDeclaration, MemberId, TypeDefinition};
use crate::{
    Cursor,
    semantics::{Binding, BindingBody, Type, TypeId, TypeTarget, ValueId},
    syntax,
};

#[derive(Default)]
pub(super) struct TypeCandidates {
    pub(super) constructor: Option<Vec<Type>>,
    pub(super) members: Vec<Option<MemberDeclaration>>,
    pub(super) result: Option<DefinitionResult>,
}

impl TypeCandidates {
    pub(super) fn member(&self, name: &str) -> Option<(usize, &MemberDeclaration)> {
        self.members.iter().enumerate().find_map(|(index, member)| {
            member
                .as_ref()
                .filter(|member| member.name.as_ref() == name)
                .map(|member| (index, member))
        })
    }
}

struct ResolvedMember {
    target: TypedExpr,
    owner_arguments: Vec<Type>,
    type_parameters: Vec<syntax::TypeParameter>,
}

pub(super) enum MemberState<'a> {
    Pending(TypeBody<'a>),
    Inferring(TypeBody<'a>),
    Checked(CheckedMembers),
    Failed(usize),
}

pub(super) fn constructed_type(owner: TypeId, type_parameters: usize) -> Type {
    Type::Named {
        target: TypeTarget::Declaration(owner),
        arguments: (0..type_parameters)
            .map(|index| Type::Named {
                target: TypeTarget::Parameter(index),
                arguments: vec![],
            })
            .collect(),
    }
}

impl<'a, 's> TypeChecker<'a, 's> {
    pub(super) fn constructor(
        &mut self,
        owner: TypeId,
        type_parameters: &[syntax::TypeParameter],
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        Ok(TypedExpr {
            ty: self.constructor_type(owner, type_parameters, cursor)?,
            kind: ExprKind::Constructor(owner),
        })
    }

    fn constructor_type(
        &mut self,
        owner: TypeId,
        type_parameters: &[syntax::TypeParameter],
        cursor: Option<Cursor>,
    ) -> Result<Type, CheckError> {
        self.record_checked_dependency(Definition::Type(owner));
        let parameters = match self.members[owner.0]
            .as_ref()
            .expect("a type has a member state")
        {
            MemberState::Pending(_) | MemberState::Inferring(_)
                if self.type_candidates[owner.0].constructor.is_some() =>
            {
                self.type_candidates[owner.0].constructor.clone().unwrap()
            }
            MemberState::Pending(body) | MemberState::Inferring(body)
                if body
                    .constructor
                    .iter()
                    .all(|parameter| parameter.item.ty.is_some()) =>
            {
                super::TypeScope {
                    scope: self.type_scopes[owner.0],
                    ..self.type_scope()
                }
                .constructor_annotations(*body)?
                .into_iter()
                .map(|ty| ty.expect("each parameter has an annotation"))
                .collect()
            }
            _ => {
                self.check_type_definition(owner, cursor)?;
                let Some(MemberState::Checked(checked)) = &self.members[owner.0] else {
                    unreachable!("the constructed type has been checked");
                };
                checked.constructor_parameters()
            }
        };
        Ok(Type::Function {
            parameters,
            result: Box::new(constructed_type(owner, type_parameters.len())),
        })
    }

    pub(super) fn check_type_definition(
        &mut self,
        owner: TypeId,
        cursor: Option<Cursor>,
    ) -> Result<(), CheckError> {
        self.record_checked_dependency(Definition::Type(owner));
        let state = self.members[owner.0]
            .as_ref()
            .expect("a type has a member state");
        let body = match state {
            MemberState::Checked(_) => return Ok(()),
            MemberState::Failed(failure) => return Err(self.propagate_failure(*failure)),
            MemberState::Inferring(_) => {
                return Err(CheckError::CannotInferCycle {
                    name: self.declarations[owner.0].name.clone(),
                    cursor,
                });
            }
            MemberState::Pending(body) => *body,
        };
        self.members[owner.0] = Some(MemberState::Inferring(body));
        let previous_definition = self.checking_definition.replace(Definition::Type(owner));

        let previous_parameters = std::mem::replace(
            &mut self.type_parameters,
            body.type_parameters.iter().collect(),
        );
        let previous_failure = self.propagated_failure.take();
        let (solution, applications) = match self.type_candidates[owner.0].result.take() {
            Some(DefinitionResult::Solved(solution)) => (Some(solution), ApplicationTypes::new()),
            Some(DefinitionResult::Unresolved(applications)) => (None, applications),
            None => (None, ApplicationTypes::new()),
        };
        let previous_solution = std::mem::replace(&mut self.binding_solution, solution);
        let previous_applications =
            std::mem::replace(&mut self.diagnostic_applications, applications);
        let checked = self.check_type_body(owner, body).and_then(|members| {
            if self.binding_solution.is_some() {
                Ok(members)
            } else {
                Err(CheckError::CannotInferDefinition {
                    name: body.name.as_str().into(),
                    cursor: body.name.cursor,
                })
            }
        });
        self.binding_solution = previous_solution;
        self.diagnostic_applications = previous_applications;
        self.checking_definition = previous_definition;

        self.type_parameters = previous_parameters;
        match checked {
            Ok(members) => {
                self.propagated_failure = previous_failure;
                self.members[owner.0] = Some(MemberState::Checked(members));
                Ok(())
            }
            Err(error) => {
                let failure = self.record_failure(&error);
                self.fail_definition(Definition::Type(owner), failure);
                Err(error)
            }
        }
    }

    fn check_type_body(
        &mut self,
        owner: TypeId,
        body: TypeBody<'a>,
    ) -> Result<CheckedMembers, CheckError> {
        let parameters: Vec<_> = body
            .constructor
            .iter()
            .map(|parameter| self.local_id(&parameter.item.name))
            .collect();
        let mut parameter_types = match &self.type_candidates[owner.0].constructor {
            Some(types) => types.iter().cloned().map(Some).collect(),
            None => self.type_scope().constructor_annotations(body)?,
        };
        let (defaults, bindings) = self.check_parameter_scope(
            body.constructor,
            &parameters,
            &mut parameter_types,
            |checker| {
                let defaults = checker.check_parameter_defaults(&parameters)?;
                let ((), bindings) = checker.with_local_bindings(body.bindings, |_| Ok(()))?;
                Ok((defaults, bindings))
            },
        )?;
        let members = body
            .bindings
            .iter()
            .zip(&bindings)
            .map(|(item, binding)| MemberDeclaration {
                name: item.item.name.as_str().into(),
                type_parameters: item.item.parameters.clone().unwrap_or_default(),
                ty: binding.expr.ty.clone(),
            })
            .collect();
        let parameters: Vec<_> = parameters
            .into_iter()
            .zip(
                parameter_types
                    .into_iter()
                    .map(|ty| ty.expect("each constructor parameter has a type")),
            )
            .collect();
        self.save_default_functions(body.name.as_str(), &parameters, defaults);
        Ok(CheckedMembers {
            native_constructor: None,
            members,
            definition: Some(TypeDefinition {
                parameters,
                bindings,
            }),
        })
    }

    pub(super) fn check_parameter_defaults(
        &mut self,
        parameters: &[ValueId],
    ) -> Result<Vec<(usize, TypedExpr)>, CheckError> {
        let defaults: Vec<_> = parameters
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(index, id)| {
                self.value_targets
                    .parameter_default(id)
                    .map(|default| (index, id, default.expr))
            })
            .collect();
        self.check_each(defaults, |checker, (index, id, default)| {
            let expected = checker.local_types.get(&id).cloned();
            checker
                .check_expr(default, expected.as_ref(), None)
                .map(|expr| (index, expr))
        })
    }

    pub(super) fn close_default_functions(&mut self, named_bindings: usize) {
        for (index, binding) in self.bindings.iter().take(named_bindings).enumerate() {
            let Some(lambda) = self.value_scopes[index].tagged_lambda(binding.name.as_str()) else {
                continue;
            };
            let super::State::Checked(value) = &binding.state else {
                continue;
            };
            for parameter in &lambda.parameters {
                let id = self.value_targets.local_id(&parameter.item.name);
                let Some(default) = self.value_targets.parameter_default(id) else {
                    continue;
                };
                if default.captures.is_empty() {
                    continue;
                }
                let mut scopes = Vec::new();
                let mut captured_depth = 0;
                let mut current = value;
                loop {
                    match &current.kind {
                        ExprKind::Ascribed(inner) => current = inner,
                        ExprKind::Body { result, bindings } => {
                            scopes.push(bindings);
                            if bindings
                                .iter()
                                .any(|binding| default.captures.contains(&binding.id))
                            {
                                captured_depth = scopes.len();
                            }
                            current = result;
                        }
                        _ => break,
                    }
                }
                let helper = self.default_functions[&id];
                let mut binding = self
                    .generated_defaults
                    .remove(&helper)
                    .expect("checked default function");
                let BindingBody::Definition(mut function) = binding.body else {
                    unreachable!()
                };
                for scope in scopes[..captured_depth].iter().rev() {
                    function = TypedExpr {
                        ty: function.ty.clone(),
                        kind: ExprKind::Body {
                            result: Box::new(function),
                            bindings: std::sync::Arc::clone(scope),
                        },
                    };
                }
                binding.body = BindingBody::Definition(function);
                self.generated_defaults.insert(helper, binding);
            }
        }
    }

    pub(super) fn save_default_functions(
        &mut self,
        name: &str,
        parameters: &[(ValueId, Type)],
        defaults: Vec<(usize, TypedExpr)>,
    ) {
        for (index, default) in defaults {
            let (id, result) = &parameters[index];
            let dependencies = &self
                .value_targets
                .parameter_default(*id)
                .expect("a checked default was resolved")
                .dependencies;
            let helper = self.default_functions[id];
            match self.checking_definition {
                Some(Definition::Binding(owner)) => {
                    if let Some(bounds) = self.checked_bounds.get(&owner) {
                        self.checked_bounds.insert(helper, bounds.clone());
                    }
                }
                Some(Definition::Type(owner)) if !self.declarations[owner.0].bounds.is_empty() => {
                    self.checked_bounds
                        .insert(helper, self.declarations[owner.0].bounds.clone());
                }
                _ => {}
            }
            self.generated_defaults.insert(
                helper,
                Binding {
                    name: format!("<default {} argument {}>", name, index + 1).into(),
                    body: BindingBody::Definition(TypedExpr {
                        ty: Type::Function {
                            parameters: dependencies
                                .iter()
                                .map(|&position| parameters[position].1.clone())
                                .collect(),
                            result: Box::new(result.clone()),
                        },
                        kind: ExprKind::Lambda {
                            parameters: dependencies
                                .iter()
                                .map(|&position| parameters[position].0)
                                .collect(),
                            body: Box::new(default),
                        },
                    }),
                },
            );
        }
    }

    pub(super) fn infer_member(
        &mut self,
        base: &'a syntax::Expr,
        name: &syntax::NameReference,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let ResolvedMember {
            target: mut member,
            owner_arguments,
            type_parameters,
        } = self.member_reference(base, name, cursor)?;
        let arguments = self.specialize_type_arguments(
            name,
            CallTypeParameters {
                fixed: &owner_arguments,
                inferred: &type_parameters,
            },
            &member.ty,
            expected,
            cursor,
        )?;
        let substitutions = owner_arguments
            .into_iter()
            .chain(arguments.iter().cloned())
            .collect::<Vec<_>>();
        member.ty = substitute(&member.ty, &substitutions);
        let ExprKind::Member { type_arguments, .. } = &mut member.kind else {
            unreachable!("a member reference has a member kind");
        };
        *type_arguments = arguments;
        self.with_contracts(member, &substitutions, cursor)
    }

    pub(super) fn infer_member_call(
        &mut self,
        base: &'a syntax::Expr,
        name: &syntax::NameReference,
        arguments: &'a [syntax::Expr],
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let member = self.member_reference(base, name, cursor)?;
        self.infer_instantiated_call(
            member.target,
            CallTypeParameters {
                fixed: &member.owner_arguments,
                inferred: &member.type_parameters,
            },
            name.into(),
            arguments,
            expected,
            cursor,
        )
    }

    fn member_reference(
        &mut self,
        base: &'a syntax::Expr,
        name: &syntax::NameReference,
        cursor: Option<Cursor>,
    ) -> Result<ResolvedMember, CheckError> {
        let base = self.check_expr(base, None, cursor)?;
        let Type::Named {
            target: TypeTarget::Declaration(owner),
            arguments: owner_arguments,
        } = &base.ty
        else {
            if matches!(&base.ty, Type::Union(_)) {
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
        let Some((member, declaration)) = self.member_declaration_for(*owner, name, cursor)? else {
            return Err(CheckError::UnknownMember {
                owner: self.describe(&base.ty),
                name: name.name.as_str().into(),
                cursor,
            });
        };
        let owner_arguments = owner_arguments.clone();
        Ok(ResolvedMember {
            target: TypedExpr {
                ty: declaration.ty.clone(),
                kind: ExprKind::Member {
                    base: Box::new(base),
                    member,
                    type_arguments: vec![],
                },
            },
            owner_arguments,
            type_parameters: declaration.type_parameters.clone(),
        })
    }

    fn member_declaration_for(
        &mut self,
        owner: TypeId,
        name: &syntax::NameReference,
        cursor: Option<Cursor>,
    ) -> Result<Option<(MemberId, &MemberDeclaration)>, CheckError> {
        let member = name.name.as_str();
        let inferred = matches!(
            self.members[owner.0],
            Some(MemberState::Pending(_) | MemberState::Inferring(_))
        ) && self.type_candidates[owner.0].member(member).is_some();
        let declaration = if inferred {
            self.record_checked_dependency(Definition::Type(owner));
            self.type_candidates[owner.0].member(member)
        } else {
            self.check_type_definition(owner, cursor)?;
            let Some(MemberState::Checked(declared)) = &self.members[owner.0] else {
                unreachable!("the receiver's type has been checked");
            };
            declared.member(member)
        };
        let Some((index, declaration)) = declaration else {
            return Ok(None);
        };
        Ok(Some((MemberId { owner, index }, declaration)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::check_bindings;
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{BindingBody, ResolveError, ValueId},
    };

    #[test]
    fn a_type_body_can_use_the_signature_of_a_binding_that_reads_its_members() {
        let module = parse_from_str(
            "type Item: {} item: Item
             type Panel = [x: Item] { draw = paint(x) }
             paint = [x] (Panel(x).draw: Item)
             result = Panel(item).draw",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let item = checked.bindings[0].ty();
        assert_eq!(checked.bindings[2].ty(), item);
        assert_eq!(
            checked.bindings[1].ty(),
            &Type::Function {
                parameters: vec![item.clone()],
                result: Box::new(item.clone())
            },
        );
    }

    #[test]
    fn a_binding_can_use_a_member_type_known_before_the_member_is_checked() {
        let module = parse_from_str(
            "type Item: {} item: Item
             type Panel = [x: Item] { draw = (paint(x): Item) }
             paint = [x] Panel(x).draw
             result = Panel(item).draw",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let item = checked.bindings[0].ty();
        assert_eq!(checked.bindings[2].ty(), item);
        assert_eq!(
            checked.bindings[1].ty(),
            &Type::Function {
                parameters: vec![item.clone()],
                result: Box::new(item.clone()),
            }
        );
    }

    #[test]
    fn an_incomplete_member_signature_can_constrain_a_recursive_call() {
        let module = parse_from_str(
            "type Item: {} item: Item
             type Panel = [] { draw = [y: Item] [z] paint(z) }
             paint = [x] (Panel().draw(x)(x): Item)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let item = checked.bindings[0].ty();
        assert_eq!(
            checked.bindings[1].ty(),
            &Type::Function {
                parameters: vec![item.clone()],
                result: Box::new(item.clone()),
            }
        );
    }

    #[test]
    fn a_known_constructor_parameter_can_break_a_cycle_with_an_unknown_parameter() {
        let module = parse_from_str(
            "type Item: {} item: Item
             type Panel = [known: Item, other] { draw = paint(other) }
             paint = [x] (Panel(x, item).draw: Item)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let item = checked.bindings[0].ty();
        assert_eq!(
            checked.bindings[1].ty(),
            &Type::Function {
                parameters: vec![item.clone()],
                result: Box::new(item.clone()),
            }
        );
        let panel = checked.type_definition(TypeId(1)).unwrap();
        assert_eq!(
            panel
                .parameters
                .iter()
                .map(|(_, ty)| ty)
                .collect::<Vec<_>>(),
            vec![item, item]
        );
    }

    #[test]
    fn a_cycle_between_a_binding_and_a_member_reports_only_one_error() {
        let module = parse_from_str(
            "type Item: {} item: Item require: [Item] Item
             type Panel = [] { draw = paint() }
             paint = [] Panel().draw
             result = require(paint())",
        )
        .unwrap();
        let errors = crate::semantics::analyze(&module).unwrap_err();
        assert!(
            matches!(errors.as_slice(), [CheckError::CannotInferCycle { .. }]),
            "{errors:?}"
        );
    }

    #[test]
    fn a_member_call_infers_its_type_arguments_without_changing_the_receivers() {
        for declaration in [
            "type Box<T>: { pick<U>: [U] T }",
            "type Box<T> = [item: T] { pick<U> = [other: U] item }",
        ] {
            let module = parse_from_str(&format!(
                "type Width: {{}} type Height: {{}}
                 {declaration}
                 box: Box<Width> width: Width height: Height
                 inferred = box.pick(height)
                 explicit = box.pick<Height>(height)
                 placeholder = box.pick<_>(height)
                 reference = box.pick<_>: [Height] Width"
            ))
            .unwrap();
            let checked = check_bindings(&module).unwrap();
            assert_eq!(checked.bindings[3].ty(), checked.bindings[1].ty());
            assert_eq!(checked.bindings[4].ty(), checked.bindings[1].ty());
            assert_eq!(checked.bindings[5].ty(), checked.bindings[1].ty());
            assert_eq!(
                checked.bindings[6].ty(),
                &Type::Function {
                    parameters: vec![named(1)],
                    result: Box::new(named(0)),
                }
            );
        }
    }

    fn named(index: usize) -> Type {
        Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        }
    }

    #[test]
    fn a_deferred_member_argument_can_use_the_receivers_type_argument() {
        let module = parse_from_str(
            "type Width: {}
             type Box<T>: { apply<U>: [[T] U] U }
             box: Box<Width>
             result = box.apply([x] x)",
        )
        .unwrap();
        assert_eq!(check_bindings(&module).unwrap().bindings[1].ty(), &named(0));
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
            BindingBody::Definition(TypedExpr {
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
        use crate::semantics::Binding;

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
            Binding {
                name: "panel".into(),
                body: BindingBody::Definition(TypedExpr {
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
