//! Root wrapper widget that timestamps frames and input for the bench.
use crate::bench;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{self, Operation, Tree, Widget};
use iced::advanced::{overlay, Clipboard, Shell};
use iced::{keyboard, mouse, window, Element, Event, Length, Rectangle, Size, Vector};

pub struct Probe<'a, M, T, R> {
    inner: Element<'a, M, T, R>,
}

impl<'a, M, T, R> Probe<'a, M, T, R> {
    pub fn new(inner: impl Into<Element<'a, M, T, R>>) -> Self {
        Self { inner: inner.into() }
    }
}

impl<'a, M, T, R: iced::advanced::Renderer> Widget<M, T, R> for Probe<'a, M, T, R> {
    fn size(&self) -> Size<Length> {
        self.inner.as_widget().size()
    }
    fn layout(&mut self, tree: &mut Tree, r: &R, limits: &layout::Limits) -> layout::Node {
        self.inner.as_widget_mut().layout(&mut tree.children[0], r, limits)
    }
    fn draw(&self, tree: &Tree, r: &mut R, t: &T, s: &renderer::Style, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle) {
        self.inner.as_widget().draw(&tree.children[0], r, t, s, l, c, v);
        bench::draw_end();
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.inner)]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.inner));
    }
    fn operate(&mut self, tree: &mut Tree, l: Layout<'_>, r: &R, op: &mut dyn Operation) {
        self.inner.as_widget_mut().operate(&mut tree.children[0], l, r, op);
    }
    fn update(&mut self, tree: &mut Tree, e: &Event, l: Layout<'_>, c: mouse::Cursor, r: &R, cb: &mut dyn Clipboard, sh: &mut Shell<'_, M>, v: &Rectangle) {
        match e {
            Event::Window(window::Event::RedrawRequested(_)) => bench::frame_begin(),
            Event::Mouse(mouse::Event::WheelScrolled { .. }) => bench::on_wheel(),
            Event::Keyboard(keyboard::Event::KeyPressed { .. }) => bench::on_key(),
            _ => {}
        }
        self.inner.as_widget_mut().update(&mut tree.children[0], e, l, c, r, cb, sh, v);
    }
    fn mouse_interaction(&self, tree: &Tree, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle, r: &R) -> mouse::Interaction {
        self.inner.as_widget().mouse_interaction(&tree.children[0], l, c, v, r)
    }
    fn overlay<'b>(&'b mut self, tree: &'b mut Tree, l: Layout<'b>, r: &R, v: &Rectangle, tr: Vector) -> Option<overlay::Element<'b, M, T, R>> {
        self.inner.as_widget_mut().overlay(&mut tree.children[0], l, r, v, tr)
    }
}

impl<'a, M: 'a, T: 'a, R: iced::advanced::Renderer + 'a> From<Probe<'a, M, T, R>> for Element<'a, M, T, R> {
    fn from(p: Probe<'a, M, T, R>) -> Self {
        Element::new(p)
    }
}

#[allow(unused)]
fn _assert(_: widget::Id) {}
