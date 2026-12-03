use super::{CheckError, Checker, Type, TypedExpr, ValueTarget};
use crate::{Cursor, syntax};
use std::ptr;

impl<'a> Checker<'a, '_> {
    pub(super) fn infer_tag(
        &mut self,
        tag: &'a syntax::Tag,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let name = tag.name.as_slice().last().expect("a tag has a name");
        let cursor = name.cursor.or(cursor);
        let ValueTarget::Constructor {
            id,
            type_parameters,
            parameters,
            tagged,
        } = self.value_targets[&ptr::from_ref(name)]
        else {
            return Err(CheckError::Unsupported {
                construct: "tags for function bindings",
                cursor,
            });
        };
        if !tagged {
            return Err(CheckError::NotTag {
                name: name.as_str().into(),
                cursor,
            });
        }
        if tag
            .children
            .as_ref()
            .is_some_and(|children| !children.is_empty())
        {
            return Err(CheckError::Unsupported {
                construct: "tag children",
                cursor,
            });
        }
        let constructor = self.constructor(id, type_parameters, cursor)?;
        let parameters = match parameters {
            Some(parameters) => parameters,
            None if matches!(&constructor.ty, Type::Function { parameters, .. } if parameters.is_empty()) => {
                &[]
            }
            None => {
                return Err(CheckError::Unsupported {
                    construct: "tags for native constructors with positional parameters",
                    cursor,
                });
            }
        };
        let mut arguments = vec![None; parameters.len()];
        for argument in &tag.arguments {
            let Some(index) = parameters
                .iter()
                .position(|parameter| parameter.item.name.as_str() == argument.name.as_str())
            else {
                return Err(CheckError::UnknownTagArgument {
                    name: argument.name.as_str().into(),
                    cursor: argument.name.cursor.or(cursor),
                });
            };
            if arguments[index].replace(&argument.value).is_some() {
                return Err(CheckError::DuplicateTagArgument {
                    name: argument.name.as_str().into(),
                    cursor: argument.name.cursor.or(cursor),
                });
            }
        }
        let arguments = arguments
            .into_iter()
            .zip(parameters)
            .map(|(argument, parameter)| {
                argument.ok_or_else(|| CheckError::MissingTagArgument {
                    name: parameter.item.name.as_str().into(),
                    cursor,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.infer_instantiated_call(
            constructor,
            type_parameters,
            &syntax::NameReference {
                name: name.clone(),
                type_arguments: None,
            },
            arguments.into_iter(),
            expected,
            cursor,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{CheckedBindingBody, ExprKind, TypeId, TypeTarget, ValueId, check_bindings},
    };

    #[test]
    fn a_qualified_tag_orders_named_arguments_and_infers_type_arguments() {
        let module = parse_from_str(
            "type Width: {}
             module ui { @export type Height: {} @export @tag type Panel<T> = [width: T, height: Height] {} }
             width: Width height: ui.Height
             panel = <ui.Panel height=(height) width=(width)/>",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let named = |id| Type::Named {
            target: TypeTarget::Declaration(TypeId(id)),
            arguments: vec![],
        };
        let panel = Type::Named {
            target: TypeTarget::Declaration(TypeId(2)),
            arguments: vec![named(0)],
        };
        let reference = |id, ty| TypedExpr {
            kind: ExprKind::Reference(ValueId(id)),
            ty,
        };
        assert_eq!(
            checked.bindings[2].body,
            CheckedBindingBody::Definition(TypedExpr {
                ty: panel.clone(),
                kind: ExprKind::Call {
                    callee: Box::new(TypedExpr {
                        ty: Type::Function {
                            parameters: vec![named(0), named(1)],
                            result: Box::new(panel),
                        },
                        kind: ExprKind::Constructor(TypeId(2)),
                    }),
                    type_arguments: vec![named(0)],
                    arguments: vec![reference(0, named(0)), reference(1, named(1))],
                },
            }),
        );
    }

    #[test]
    fn named_arguments_must_supply_each_constructor_parameter_once() {
        let module = |tag| {
            parse_from_str(&format!(
                "type Width: {{}} @tag type Panel = [width: Width] {{}} width: Width panel = {tag}"
            ))
            .unwrap()
        };
        assert!(matches!(
            check_bindings(&module("<Panel/>")),
            Err(CheckError::MissingTagArgument { name, .. }) if name.as_ref() == "width"
        ));
        assert!(matches!(
            check_bindings(&module("<Panel height=(width)/>")),
            Err(CheckError::UnknownTagArgument { name, .. }) if name.as_ref() == "height"
        ));
        assert!(matches!(
            check_bindings(&module("<Panel width=(width) width=(width)/>")),
            Err(CheckError::DuplicateTagArgument { name, .. }) if name.as_ref() == "width"
        ));
    }

    #[test]
    fn an_untagged_constructor_can_be_called_but_cannot_be_used_as_a_tag() {
        let constructors = "type Plain = [] {} @tag type Tagged = [] {}";
        let module = parse_from_str(&format!(
            "{constructors} plain = Plain() tagged = <Tagged/>"
        ))
        .unwrap();
        assert_eq!(check_bindings(&module).unwrap().bindings.len(), 2);

        let module = parse_from_str(&format!("{constructors} plain = <Plain/>")).unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::NotTag { name, .. }) if name.as_ref() == "Plain"
        ));
    }
}
