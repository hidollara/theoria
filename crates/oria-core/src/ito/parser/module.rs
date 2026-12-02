use super::attribute::attributed;
use super::expr::{BINDING_DEFINITION, EXPR, PARAMETER};
use super::identifier::{IDENTIFIER, QUALIFIED_NAME};
use super::rule::{
    CLOSE_BRACE, CLOSE_BRACKET, COLON, COMMA, EQUAL, OPEN_BRACE, OPEN_BRACKET, Rule, choice,
    keyword, list, map, optional, repeated, sequence,
};
use super::types::{CONTRACT_REF, TYPE, TYPE_ARGUMENTS, TYPE_PARAMETERS};
use super::util::delimited;
use crate::syntax::{
    Attributed, BindingBody, BindingDefinition, Module, ModuleItem, Parameter, Type, TypeMember,
};

enum TypeBody {
    Declaration {
        constructor: Option<Vec<Attributed<Type>>>,
        members: Vec<Attributed<TypeMember>>,
    },
    Definition {
        constructor: Vec<Attributed<Parameter>>,
        bindings: Vec<Attributed<BindingDefinition>>,
    },
}

static MODULE_ITEM: &dyn Rule<Output = ModuleItem> = &module_item();
static ALIAS: &dyn Rule<Output = ModuleItem> = &alias();
static TYPE_ITEM: &dyn Rule<Output = ModuleItem> = &type_item();
static CONTRACT: &dyn Rule<Output = ModuleItem> = &contract();
static IMPLEMENTATION: &dyn Rule<Output = ModuleItem> = &implementation();
static BINDING: &dyn Rule<Output = ModuleItem> = &binding();

pub(super) static BODY: &dyn Rule<Output = Module> = &map(
    repeated(attributed(choice([
        &MODULE_ITEM,
        &ALIAS,
        &TYPE_ITEM,
        &CONTRACT,
        &IMPLEMENTATION,
        &BINDING,
    ]))),
    |items| Module { items },
);

const fn module_item() -> impl Rule<Output = ModuleItem> {
    map(
        sequence![
            keyword("module"),
            &IDENTIFIER,
            optional(delimited(OPEN_BRACE, &BODY, CLOSE_BRACE))
        ],
        |(_, name, body)| match body {
            Some(body) => ModuleItem::Module { name, body },
            None => ModuleItem::ExternalModule { name },
        },
    )
}

const fn alias() -> impl Rule<Output = ModuleItem> {
    map(
        sequence![
            keyword("alias"),
            &IDENTIFIER,
            optional(&TYPE_PARAMETERS),
            EQUAL,
            &QUALIFIED_NAME,
            optional(&TYPE_ARGUMENTS),
        ],
        |(_, name, parameters, _, target, type_arguments)| ModuleItem::Alias {
            name,
            parameters,
            target,
            type_arguments,
        },
    )
}

const fn type_item() -> impl Rule<Output = ModuleItem> {
    static DECLARATION: &dyn Rule<Output = TypeBody> = &{
        let constructor = list(OPEN_BRACKET, attributed(&TYPE), COMMA, CLOSE_BRACKET);
        let members = list(OPEN_BRACE, attributed(type_member()), COMMA, CLOSE_BRACE);
        map(
            sequence![COLON, optional(constructor), members],
            |(_, constructor, members)| TypeBody::Declaration {
                constructor,
                members,
            },
        )
    };
    static DEFINITION: &dyn Rule<Output = TypeBody> = &{
        let constructor = list(OPEN_BRACKET, &PARAMETER, COMMA, CLOSE_BRACKET);
        let bindings = delimited(OPEN_BRACE, repeated(&BINDING_DEFINITION), CLOSE_BRACE);
        map(
            sequence![EQUAL, constructor, bindings],
            |(_, constructor, bindings)| TypeBody::Definition {
                constructor,
                bindings,
            },
        )
    };
    map(
        sequence![
            keyword("type"),
            &IDENTIFIER,
            optional(&TYPE_PARAMETERS),
            choice([&DECLARATION, &DEFINITION])
        ],
        |(_, name, parameters, body)| match body {
            TypeBody::Declaration {
                constructor,
                members,
            } => ModuleItem::TypeDeclaration {
                name,
                parameters,
                constructor,
                members,
            },
            TypeBody::Definition {
                constructor,
                bindings,
            } => ModuleItem::TypeDefinition {
                name,
                parameters,
                constructor,
                bindings,
            },
        },
    )
}

const fn type_member() -> impl Rule<Output = TypeMember> {
    map(
        sequence![&IDENTIFIER, optional(&TYPE_PARAMETERS), COLON, &TYPE],
        |(name, parameters, _, ty)| TypeMember {
            name,
            parameters,
            ty,
        },
    )
}

const fn contract() -> impl Rule<Output = ModuleItem> {
    map(
        sequence![
            keyword("contract"),
            &IDENTIFIER,
            optional(&TYPE_PARAMETERS),
            COLON,
            &TYPE
        ],
        |(_, name, parameters, _, result)| ModuleItem::Contract {
            name,
            parameters,
            result,
        },
    )
}

const fn implementation() -> impl Rule<Output = ModuleItem> {
    map(
        sequence![
            keyword("impl"),
            optional(&TYPE_PARAMETERS),
            &TYPE,
            COLON,
            &CONTRACT_REF,
            optional(sequence![EQUAL, &EXPR]),
        ],
        |(_, parameters, target, _, contract, body)| ModuleItem::Impl {
            parameters,
            target,
            contract,
            body: body.map(|(_, expr)| expr),
        },
    )
}

const fn binding() -> impl Rule<Output = ModuleItem> {
    static DECLARATION: &dyn Rule<Output = BindingBody> = &{
        map(sequence![COLON, &TYPE], |(_, ty)| {
            BindingBody::Declaration(ty)
        })
    };
    static DEFINITION: &dyn Rule<Output = BindingBody> = &{
        map(sequence![EQUAL, &EXPR], |(_, expr)| {
            BindingBody::Definition(expr)
        })
    };
    map(
        sequence![
            &IDENTIFIER,
            optional(&TYPE_PARAMETERS),
            choice([&DECLARATION, &DEFINITION])
        ],
        |(name, parameters, body)| ModuleItem::Binding {
            name,
            parameters,
            body,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::BODY;
    use crate::input::StrInput;
    use crate::ito::Cursor;
    use crate::ito::lexer::Lexer;
    use crate::ito::parser::rule::Rule;
    use crate::ito::parser::rule::{CLOSE_BRACE, OPEN_BRACE, sequence};
    use crate::syntax::{Attributed, Identifier, Module, ModuleItem};

    #[test]
    fn empty_body_leaves_the_closing_brace_unread() {
        let braced = sequence![OPEN_BRACE, &BODY, CLOSE_BRACE];
        let parsed = braced
            .apply(&mut Lexer::new(&mut StrInput::new("{}")))
            .unwrap();
        assert_eq!(
            parsed,
            (
                Cursor::default(),
                Module { items: vec![] },
                Cursor::default().advanced(['{'])
            )
        );
    }

    #[test]
    fn invalid_braced_body_reports_expectations_at_the_failed_token() {
        let rule = sequence![OPEN_BRACE, &BODY, CLOSE_BRACE];
        for (text, diagnostic) in [
            ("{ )", "expected } at line 1, column 3"),
            ("{ type )", "expected an identifier at line 1, column 8"),
        ] {
            let error = rule
                .apply(&mut Lexer::new(&mut StrInput::new(text)))
                .unwrap_err();
            assert_eq!(error.to_string(), diagnostic);
        }
    }

    #[test]
    fn body_stops_before_a_closing_brace_with_leading_trivia() {
        let text = "type Canvas:{}// trailing\n}";
        let rule = sequence![&BODY, CLOSE_BRACE];
        let parsed = rule
            .apply(&mut Lexer::new(&mut StrInput::new(text)))
            .unwrap();
        assert_eq!(
            parsed,
            (
                Module {
                    items: vec![Attributed {
                        attributes: vec![],
                        item: ModuleItem::TypeDeclaration {
                            name: Identifier::new("Canvas")
                                .unwrap()
                                .with_cursor(Cursor::default().advanced("type ".chars())),
                            parameters: None,
                            constructor: None,
                            members: vec![],
                        },
                    }],
                },
                Cursor::default().advanced("type Canvas:{}// trailing\n".chars())
            )
        );
    }
}
