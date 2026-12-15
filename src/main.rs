#![forbid(unsafe_code)]
//! SigmaOS-etc-group CLI — /etc/group management.
//!
//!   grp list                      List groups
//!   grp get <name>                Show one group
//!   grp add <name> [gid] [member...]   Add group (gid 0/omitted = auto)
//!   grp del <name>                Remove group
//!   grp member add <group> <user>     Add member (gpasswd -a)
//!   grp member del <group> <user>     Remove member (gpasswd -d)
//!   grp gid <group> <gid>         Change GID (groupmod -g)
//!   grp rename <old> <new>        Rename group (groupmod -n)
//!
//! File: /etc/group or $SIGMAOS_GROUP. Writes need appropriate privileges.

use std::process::ExitCode;

use etc_group::{valid_group_name, GroupStore};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-etc-group: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-etc-group <command>\n\
         \n\
         commands:\n\
         \x20 list\n\
         \x20 get <name>\n\
         \x20 add <name> [gid] [member...]\n\
         \x20 del <name>\n\
         \x20 member add <group> <user>\n\
         \x20 member del <group> <user>\n\
         \x20 gid <group> <gid>\n\
         \x20 rename <old> <new>";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn store() -> GroupStore {
    GroupStore::system()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        help();
    }
    let store = store();
    match args[0].as_str() {
        "list" => match store.load() {
            Ok(groups) => {
                for g in &groups {
                    println!("{}:x:{}:{}", g.name, g.gid, g.members.join(","));
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "get" => {
            let Some(name) = args.get(1) else {
                return fail("usage: get <name>");
            };
            match store.load() {
                Ok(groups) => match groups.iter().find(|g| g.name == *name) {
                    Some(g) => {
                        println!("{}:x:{}:{}", g.name, g.gid, g.members.join(","));
                        ExitCode::SUCCESS
                    }
                    None => fail(format!("group {name:?} not found")),
                },
                Err(e) => fail(e),
            }
        }
        "add" => {
            let Some(name) = args.get(1) else {
                return fail("usage: add <name> [gid] [member...]");
            };
            // Optional numeric gid in position 2; rest are members.
            let (gid, members) = match args.get(2) {
                Some(g) if g.chars().all(|c| c.is_ascii_digit()) => {
                    let gid: u32 = match g.parse() {
                        Ok(v) => v,
                        Err(_) => return fail(format!("invalid gid {g:?}")),
                    };
                    (gid, &args[3..])
                }
                _ => (0, &args[2..]),
            };
            match store.add(
                name,
                gid,
                &members.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            ) {
                Ok(g) => {
                    println!("group {name} added (gid {g})");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "del" => {
            let Some(name) = args.get(1) else {
                return fail("usage: del <name>");
            };
            match store.remove(name) {
                Ok(()) => {
                    println!("group {name} removed");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "member" => {
            let (Some(op), Some(group), Some(user)) = (args.get(1), args.get(2), args.get(3))
            else {
                return fail("usage: member add|del <group> <user>");
            };
            let res = match op.as_str() {
                "add" => store.add_member(group, user),
                "del" | "remove" => store.remove_member(group, user),
                _ => return fail("member op must be add or del"),
            };
            match res {
                Ok(()) => {
                    println!(
                        "{user} {} member of {group}",
                        if op == "add" {
                            "added to"
                        } else {
                            "removed from"
                        }
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "gid" => {
            let (Some(group), Some(g)) = (args.get(1), args.get(2)) else {
                return fail("usage: gid <group> <gid>");
            };
            let gid: u32 = match g.parse() {
                Ok(v) => v,
                Err(_) => return fail(format!("invalid gid {g:?}")),
            };
            match store.set_gid(group, gid) {
                Ok(()) => {
                    println!("{group} gid set to {gid}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "rename" => {
            let (Some(old), Some(new)) = (args.get(1), args.get(2)) else {
                return fail("usage: rename <old> <new>");
            };
            if !valid_group_name(new) {
                return fail(format!("invalid group name {new:?}"));
            }
            match store.rename(old, new) {
                Ok(()) => {
                    println!("{old} renamed to {new}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        _ => usage(),
    }
}
