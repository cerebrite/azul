use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use super::{AppWindow, State};

pub fn bind(_window: &AppWindow, _state: Rc<RefCell<State>>) {}

pub fn open(_window: &AppWindow, _state: &Rc<RefCell<State>>, _path: &Path) {}
