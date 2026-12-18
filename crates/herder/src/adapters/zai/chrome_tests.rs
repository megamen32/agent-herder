use super::*;
use crate::adapters::browser::{BrowserActivity, BrowserAttachment, BrowserSubmitError};
use serde_json::json;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

const OLD: &str = "aaaa000000000001";
const FRESH: &str = "bbbb000000000002";
const TEXT: &str = "same text";

mod fixture;
mod send_flow;
mod uploads;
use fixture::*;
