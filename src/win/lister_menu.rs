//! Native input for the menu of a standalone Lister window.

use crate::viewer::ListerMenu;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{RDW_INTERNALPAINT, RDW_UPDATENOW, RedrawWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

const SUBCLASS: usize = 0x4C4D;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Input {
    Toggle,
    Open(ListerMenu),
    Dismiss,
}

struct Menu {
    ctx: egui::Context,
    viewport: egui::ViewportId,
    input: Option<Input>,
    bare_alt: bool,
    // None while a dialog owns Lister's keyboard.
    plugins: Option<bool>,
    swallow_syschar: bool,
    return_focus: HWND,
}

thread_local! {
    static MENUS: RefCell<HashMap<usize, Menu>> = RefCell::default();
}

pub(super) fn is_attached(window: HWND) -> bool {
    MENUS.with_borrow(|menus| menus.contains_key(&(window.0 as usize)))
}

pub(crate) fn take_input(window: HWND, ctx: &egui::Context, plugins: Option<bool>) -> (Option<Input>, bool) {
    MENUS.with_borrow_mut(|menus| {
        let key = window.0 as usize;
        if let Some(menu) = menus.get_mut(&key) {
            menu.plugins = plugins;
            return (menu.input.take(), menu.bare_alt);
        }
        if unsafe { SetWindowSubclass(window, Some(window_proc), SUBCLASS, 0).as_bool() } {
            menus.insert(
                key,
                Menu {
                    ctx: ctx.clone(),
                    viewport: ctx.viewport_id(),
                    input: None,
                    bare_alt: false,
                    plugins,
                    swallow_syschar: false,
                    return_focus: HWND::default(),
                },
            );
        }
        (None, false)
    })
}

pub(crate) fn restore_focus(window: HWND) {
    let child = MENUS.with_borrow_mut(|menus| {
        menus
            .get_mut(&(window.0 as usize))
            .map(|menu| std::mem::take(&mut menu.return_focus))
    });
    if let Some(child) = child
        && unsafe { GetFocus() == window && IsChild(window, child).as_bool() }
    {
        unsafe {
            let _ = SetFocus(Some(child));
        }
    }
}

pub(crate) fn handle_message(window: HWND, msg: u32, key: WPARAM, flags: LPARAM) -> bool {
    let vk = key.0 as u16;
    let update = MENUS.with_borrow_mut(|menus| {
        let menu = menus.get_mut(&(window.0 as usize))?;
        let was_held = menu.bare_alt;
        let mut handled = false;
        let mut activate = false;
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let repeat = flags.0 & (1 << 30) != 0;
                let unmodified = !super::down(VK_CONTROL.0) && !super::down(VK_SHIFT.0);
                menu.swallow_syschar = false;
                if vk != VK_MENU.0 || !repeat {
                    menu.bare_alt = vk == VK_MENU.0 && unmodified;
                }
                if msg == WM_SYSKEYDOWN
                    && (0x41..=0x5A).contains(&vk)
                    && unmodified
                    && (was_held || flags.0 & (1 << 29) != 0)
                    && let Some(heading) = menu.plugins.and_then(|plugins| {
                        char::from_u32(u32::from(vk)).and_then(|letter| ListerMenu::from_mnemonic(letter, plugins))
                    })
                {
                    menu.swallow_syschar = true;
                    handled = true;
                    if !repeat {
                        menu.input = Some(Input::Open(heading));
                        activate = true;
                    }
                }
            }
            WM_SYSCHAR => handled = std::mem::take(&mut menu.swallow_syschar),
            WM_KEYUP | WM_SYSKEYUP if vk == VK_MENU.0 => {
                if std::mem::take(&mut menu.bare_alt) {
                    menu.input = (menu.input != Some(Input::Toggle)).then_some(Input::Toggle);
                    handled = true;
                    activate = true;
                }
            }
            WM_KILLFOCUS | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                menu.bare_alt = false;
                menu.swallow_syschar = false;
            }
            _ => {}
        }
        let focus = if activate { unsafe { GetFocus() } } else { HWND::default() };
        let focus_child = activate && unsafe { IsChild(window, focus).as_bool() };
        if focus_child {
            menu.return_focus = focus;
        }
        let repaint = (activate || was_held != menu.bare_alt).then(|| (menu.ctx.clone(), menu.viewport));
        Some((handled, repaint, focus_child))
    });
    let Some((handled, repaint, focus_child)) = update else { return false };
    if focus_child {
        unsafe {
            let _ = SetFocus(Some(window));
        }
    }
    if let Some((ctx, viewport)) = repaint {
        ctx.request_repaint_of(viewport);
    }
    handled
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_NCLBUTTONDOWN if wparam.0 == HTCAPTION as usize => {
            MENUS.with_borrow_mut(|menus| {
                if let Some(menu) = menus.get_mut(&(window.0 as usize)) {
                    menu.bare_alt = false;
                    menu.input = Some(Input::Dismiss);
                }
            });
            // Present the closed menu before the native move loop begins.
            unsafe {
                let _ = RedrawWindow(Some(window), None, None, RDW_INTERNALPAINT | RDW_UPDATENOW);
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_SYSCHAR | WM_KEYUP | WM_SYSKEYUP | WM_KILLFOCUS | WM_LBUTTONDOWN
        | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            if handle_message(window, msg, wparam, lparam) {
                return LRESULT(0);
            }
        }
        WM_SYSCOMMAND if wparam.0 & 0xFFF0 == SC_KEYMENU as usize && lparam.0 == 0 => {
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            MENUS.with_borrow_mut(|menus| {
                menus.remove(&(window.0 as usize));
            });
            unsafe {
                let _ = RemoveWindowSubclass(window, Some(window_proc), id);
            }
        }
        _ => {}
    }
    unsafe { DefSubclassProc(window, msg, wparam, lparam) }
}
