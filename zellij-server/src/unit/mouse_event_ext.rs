//! Test-only constructors for `MouseEvent`, which zellij-utils no longer
//! provides now that production code doesn't need them.
#![allow(dead_code)]

use zellij_utils::input::mouse::{MouseEvent, MouseEventType};
use zellij_utils::position::Position;

pub trait MouseEventExt: Sized {
    fn new_buttonless_motion(position: Position) -> Self;
    fn new_left_press_event(position: Position) -> Self;
    fn new_right_press_event(position: Position) -> Self;
    fn new_middle_press_event(position: Position) -> Self;
    fn new_middle_release_event(position: Position) -> Self;
    fn new_left_release_event(position: Position) -> Self;
    fn new_left_motion_event(position: Position) -> Self;
    fn new_right_release_event(position: Position) -> Self;
    fn new_right_motion_event(position: Position) -> Self;
    fn new_middle_motion_event(position: Position) -> Self;
    fn new_left_press_with_alt_event(position: Position) -> Self;
    fn new_right_press_with_alt_event(position: Position) -> Self;
    fn new_left_press_with_ctrl_event(position: Position) -> Self;
    fn new_left_motion_with_ctrl_event(position: Position) -> Self;
    fn new_left_release_with_ctrl_event(position: Position) -> Self;
    fn new_left_motion_with_alt_event(position: Position) -> Self;
    fn new_scroll_up_event(position: Position) -> Self;
    fn new_scroll_down_event(position: Position) -> Self;
    fn new_scroll_left_event(position: Position) -> Self;
    fn new_scroll_right_event(position: Position) -> Self;
    fn new_alt_scroll_up_event(position: Position) -> Self;
    fn new_alt_scroll_down_event(position: Position) -> Self;
    fn new_ctrl_scroll_up_event(position: Position) -> Self;
    fn new_ctrl_scroll_down_event(position: Position) -> Self;
}

impl MouseEventExt for MouseEvent {
    fn new_buttonless_motion(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Motion,
            left: false,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_left_press_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: true,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_right_press_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: true,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_middle_press_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: true,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_middle_release_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Release,
            left: false,
            right: false,
            middle: true,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_left_release_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Release,
            left: true,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_left_motion_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Motion,
            left: true,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_right_release_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Release,
            left: false,
            right: true,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_right_motion_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Motion,
            left: false,
            right: true,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_middle_motion_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Motion,
            left: false,
            right: false,
            middle: true,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_left_press_with_alt_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: true,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: true,
            ctrl: false,
            position,
        };
        event
    }
    fn new_right_press_with_alt_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: true,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: true,
            ctrl: false,
            position,
        };
        event
    }
    fn new_left_press_with_ctrl_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: true,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: true,
            position,
        };
        event
    }
    fn new_left_motion_with_ctrl_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Motion,
            left: true,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: true,
            position,
        };
        event
    }
    fn new_left_release_with_ctrl_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Release,
            left: true,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: true,
            position,
        };
        event
    }
    fn new_left_motion_with_alt_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Motion,
            left: true,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: true,
            ctrl: false,
            position,
        };
        event
    }
    fn new_scroll_up_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: false,
            wheel_up: true,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_scroll_down_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: true,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_scroll_left_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: true,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_scroll_right_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: false,
            wheel_left: false,
            wheel_right: true,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: false,
            position,
        };
        event
    }
    fn new_alt_scroll_up_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: false,
            wheel_up: true,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: true,
            ctrl: false,
            position,
        };
        event
    }
    fn new_alt_scroll_down_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: true,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: true,
            ctrl: false,
            position,
        };
        event
    }
    fn new_ctrl_scroll_up_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: false,
            wheel_up: true,
            wheel_down: false,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: true,
            position,
        };
        event
    }
    fn new_ctrl_scroll_down_event(position: Position) -> Self {
        let event = MouseEvent {
            event_type: MouseEventType::Press,
            left: false,
            right: false,
            middle: false,
            wheel_up: false,
            wheel_down: true,
            wheel_left: false,
            wheel_right: false,
            wheel_lines: 0,
            shift: false,
            alt: false,
            ctrl: true,
            position,
        };
        event
    }
}
