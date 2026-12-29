//! Windows has no hold yet: [`crate::Holds::parse`] never turns the holds
//! on there, and a hold asked for anyway is refused rather than made
//! quietly absent.

use std::ffi::OsString;

use super::{Outer, Report};

pub(super) enum Hold {}

impl Hold {
    pub(super) fn new(_limits: &super::Limits, _outer: Outer) -> std::io::Result<Option<Hold>> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Windows has no step sandbox: a step or applet whose `network` is \
             \"none\" cannot be held there",
        ))
    }

    pub(super) fn argv(
        &self,
        _program: OsString,
        _args: Vec<OsString>,
    ) -> (OsString, Vec<OsString>) {
        match *self {}
    }

    pub(super) fn apply(&self, _cmd: &mut std::process::Command) {
        match *self {}
    }

    pub(super) fn watch(self, _report: Report) -> std::io::Result<Watch> {
        match self {}
    }
}

pub(super) struct Watch;
