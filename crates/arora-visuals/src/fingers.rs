//! The fingers on a touch screen, read from the pointers `bevy_picking`
//! keeps: one per finger, from the moment it lands until it lifts.
//!
//! A finger moves no mouse button and no cursor, so whatever follows a drag
//! by the mouse's buttons and the window's cursor never sees one. What
//! follows a finger reads it here instead: where it is, and whether it is
//! still down.

use bevy::ecs::system::SystemParam;
use bevy::picking::pointer::{Location, PointerId, PointerLocation, PointerPressState};
use bevy::prelude::*;

/// The fingers down now ([module docs](self)).
#[derive(SystemParam)]
pub(crate) struct Fingers<'w, 's> {
    pointers: Query<
        'w,
        's,
        (
            &'static PointerId,
            &'static PointerLocation,
            &'static PointerPressState,
        ),
    >,
}

impl Fingers<'_, '_> {
    /// Where `finger` is, if it is still down. A finger lifted, cancelled or
    /// never seen is not.
    pub(crate) fn down(&self, finger: PointerId) -> Option<&Location> {
        self.all_down()
            .find(|(id, _)| *id == finger)
            .map(|(_, at)| at)
    }

    /// Every finger down now, with where it is.
    pub(crate) fn all_down(&self) -> impl Iterator<Item = (PointerId, &Location)> {
        self.pointers
            .iter()
            .filter(|(id, _, press)| id.is_touch() && press.is_primary_pressed())
            .filter_map(|(id, at, _)| at.location().map(|at| (*id, at)))
    }
}
