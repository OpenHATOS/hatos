//! Files fields keep vertical arrows away from application shortcuts while focused.
use super::Message;
use crate::render::{Element, Renderer};
use iced_core::{
    Clipboard, Event, Layout, Length, Rectangle, Shell, Size, Theme,
    keyboard::{self, Key, key::Named},
    layout, mouse, renderer, text,
    widget::{Operation, Tree, Widget, tree},
};
use iced_widget::text_input::{State, TextInput};

pub struct FilesInput<'a>(pub TextInput<'a, Message, Theme, Renderer>);

impl Widget<Message, Theme, Renderer> for FilesInput<'_> {
    fn tag(&self) -> tree::Tag {
        self.0.tag()
    }

    fn state(&self) -> tree::State {
        self.0.state()
    }

    fn diff(&self, tree: &mut Tree) {
        self.0.diff(tree);
    }

    fn size(&self) -> Size<Length> {
        Widget::size(&self.0)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        Widget::layout(&mut self.0, tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.0.operate(tree, layout, renderer, operation);
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        Widget::draw(
            &self.0, tree, renderer, theme, style, layout, cursor, viewport,
        );
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if matches!(
            event,
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(Named::ArrowUp | Named::ArrowDown),
                ..
            })
        ) && tree
            .state
            .downcast_ref::<State<<Renderer as text::Renderer>::Paragraph>>()
            .is_focused()
        {
            shell.capture_event();
        } else {
            self.0.update(
                tree, event, layout, cursor, renderer, clipboard, shell, viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.0
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }
}

impl<'a> From<FilesInput<'a>> for Element<'a, Message> {
    fn from(field: FilesInput<'a>) -> Self {
        Self::new(field)
    }
}
