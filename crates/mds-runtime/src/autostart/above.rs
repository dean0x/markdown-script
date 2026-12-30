//! The folders above the copy of the program: only this user and the administrator may
//! change what they hold.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use rustix::io::Errno;

use super::{AutostartError, FolderOwner};
use crate::text::{io_cause, safe_inline, safe_path};
use crate::write::{self, CappedRead};

/// The most bytes of the list of the users, or of the groups.
const MAX_ACCOUNT_BYTES: u64 = 8 * 1024 * 1024;

/// What the system says about the rights of one folder.
#[derive(Clone, Copy)]
struct Rights {
    owner: u32,
    mode: u32,
    group: u32,
}

/// What says who can write a folder through its group.
struct Lists {
    access_list: bool,
    users: String,
    groups: String,
}

/// Whether a user other than `me` and the administrator can change what a folder with
/// these rights holds. A folder with the sticky bit lets a user change only the entries of
/// that user. `lists` is asked only when a group can write the folder.
fn others_can_write(folder: Rights, me: u32, lists: impl FnOnce() -> Option<Lists>) -> bool {
    if folder.owner != me && folder.owner != 0 {
        return true;
    }
    if folder.mode & 0o1000 != 0 {
        return false;
    }
    if folder.mode & 0o002 != 0 {
        return true;
    }
    // With an access list the group bits are its mask, so other users can have the right.
    folder.mode & 0o020 != 0
        && !lists().is_some_and(|lists| {
            !lists.access_list && own_group(folder.group, me, &lists.users, &lists.groups)
        })
}

/// A line of the list of the users.
struct UserLine<'a> {
    name: &'a str,
    uid: u32,
    gid: u32,
}

/// A line of the list of the groups.
struct GroupLine<'a> {
    name: &'a str,
    gid: u32,
    members: &'a str,
}

/// A name of a user or a group. `+` and `-` start a line that asks a network directory.
fn name_field(field: &str) -> Option<&str> {
    (!field.is_empty() && !field.starts_with(['+', '-'])).then_some(field)
}

/// A number in digits alone.
fn number_field(field: &str) -> Option<u32> {
    if !field.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    field.parse().ok()
}

fn user_line(line: &str) -> Option<UserLine<'_>> {
    let fields: Vec<&str> = line.split(':').collect();
    let [name, _, uid, gid, _, _, _] = fields[..] else {
        return None;
    };
    Some(UserLine {
        name: name_field(name)?,
        uid: number_field(uid)?,
        gid: number_field(gid)?,
    })
}

fn group_line(line: &str) -> Option<GroupLine<'_>> {
    let fields: Vec<&str> = line.split(':').collect();
    let [name, _, gid, members] = fields[..] else {
        return None;
    };
    Some(GroupLine {
        name: name_field(name)?,
        gid: number_field(gid)?,
        members,
    })
}

/// Each line of `text` that is not empty and no comment. `None`: one does not parse.
fn parsed<'a, T>(text: &'a str, line: impl Fn(&'a str) -> Option<T>) -> Option<Vec<T>> {
    text.lines()
        .filter(|text| !text.is_empty() && !text.starts_with('#'))
        .map(line)
        .collect()
}

/// Whether the group `gid` is the group of the user `me` alone: the primary group of this
/// user, with the same name, with no other member and the primary group of no other user.
/// Not so when a line does not parse, or the user or the group is not there.
fn own_group(gid: u32, me: u32, users: &str, groups: &str) -> bool {
    let (Some(users), Some(groups)) = (parsed(users, user_line), parsed(groups, group_line)) else {
        return false;
    };
    // A second name with the number of this user is the same user.
    let names: Vec<&str> = users
        .iter()
        .filter(|user| user.uid == me)
        .map(|user| user.name)
        .collect();
    let Some(&name) = names.first() else {
        return false;
    };
    let primary = users.iter().all(|user| {
        if user.uid == me || names.contains(&user.name) {
            user.uid == me && user.gid == gid
        } else {
            user.gid != gid
        }
    });
    // Each line with the number or with the name must say the same.
    let mut lines = groups
        .iter()
        .filter(|group| group.gid == gid || group.name == name)
        .peekable();
    primary
        && lines.peek().is_some()
        && lines.all(|group| {
            group.gid == gid
                && group.name == name
                && group
                    .members
                    .split(',')
                    .all(|member| member.is_empty() || names.contains(&member))
        })
}

fn folder_owner(owner: u32, me: u32) -> FolderOwner {
    if owner == me {
        FolderOwner::Me
    } else if owner == 0 {
        FolderOwner::Administrator
    } else {
        FolderOwner::Other
    }
}

/// The text of the list of the users or of the groups. `None`: it can not be read whole.
fn account_list(file: &Path) -> Option<String> {
    let file = fs::File::open(file).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    match write::read_opened_capped(file, meta.len(), MAX_ACCOUNT_BYTES, false).ok()? {
        CappedRead::Bytes { bytes, .. } => String::from_utf8(bytes).ok(),
        CappedRead::TooLarge => None,
    }
}

/// Whether the read of the access list of a folder found one. `None`: the read failed for
/// a reason that does not say.
fn has_list(read: Result<usize, Errno>) -> Option<bool> {
    match read {
        Ok(_) => Some(true),
        Err(Errno::NODATA | Errno::NOTSUP) => Some(false),
        Err(_) => None,
    }
}

fn access_list(folder: &Path) -> Option<bool> {
    #[cfg(target_os = "linux")]
    let read = rustix::fs::lgetxattr_query(folder, "system.posix_acl_access");
    #[cfg(not(target_os = "linux"))]
    let read = {
        let _ = folder;
        Err(Errno::NOSYS)
    };
    has_list(read)
}

/// The values of this computer that say who can write `folder` through its group. `None`:
/// one can not be read. Only Linux is asked: on each other system a folder that a group can
/// write stays refused.
fn lists_of(folder: &Path) -> Option<Lists> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    Some(Lists {
        access_list: access_list(folder)?,
        users: account_list(Path::new("/etc/passwd"))?,
        groups: account_list(Path::new("/etc/group"))?,
    })
}

/// Check `folder`, a canonical path, and each folder above it.
pub(super) fn closed_to_others(folder: &Path) -> Result<(), AutostartError> {
    let me = rustix::process::geteuid().as_raw();
    for above in folder.ancestors() {
        let meta = fs::symlink_metadata(above)
            .map_err(|e| AutostartError::Program(safe_inline(io_cause(&e))))?;
        if !meta.is_dir() {
            return Err(AutostartError::Program(format!(
                "{} is not a folder, so nothing is registered",
                safe_path(above)
            )));
        }
        let rights = Rights {
            owner: meta.uid(),
            mode: meta.mode(),
            group: meta.gid(),
        };
        if others_can_write(rights, me, || lists_of(above)) {
            return Err(AutostartError::Writable {
                folder: above.to_owned(),
                owner: folder_owner(rights.owner, me),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    const ME: u32 = 1000;
    const OWN: u32 = 1000;
    const USERS: &str = "root:x:0:0:root:/root:/bin/bash\n\
                         # a comment\n\
                         \n\
                         sam:x:1000:1000:Sam,,,:/home/sam:/bin/bash\n\
                         bob:x:1001:1001::/home/bob:/bin/sh\n";
    const GROUPS: &str = "root:x:0:\nsam:x:1000:\nbob:x:1001:\nstaff:x:50:bob\n";

    fn lists(users: &str, groups: &str) -> Option<Lists> {
        Some(Lists {
            access_list: false,
            users: users.to_owned(),
            groups: groups.to_owned(),
        })
    }

    fn rights(owner: u32, mode: u32, group: u32) -> Rights {
        Rights { owner, mode, group }
    }

    /// A folder of this user that its group `group` can write.
    fn open(group: u32, users: &str, groups: &str) -> bool {
        others_can_write(rights(ME, 0o775, group), ME, || lists(users, groups))
    }

    #[test]
    fn only_this_user_and_the_administrator_can_change_a_closed_folder() {
        let unread = || -> Option<Lists> { panic!("no group can write this folder") };
        for (owner, mode) in [(ME, 0o700), (0, 0o755)] {
            assert!(!others_can_write(rights(owner, mode, OWN), ME, unread));
        }
        // A folder of temporary files.
        assert!(!others_can_write(rights(0, 0o1777, 0), ME, unread));
        assert!(
            others_can_write(rights(1001, 0o755, 1001), ME, unread),
            "another owner"
        );
        for mode in [0o757, 0o777] {
            assert!(
                others_can_write(rights(ME, mode, OWN), ME, unread),
                "all users"
            );
        }
        assert!(
            others_can_write(rights(0, 0o777, 0), ME, unread),
            "all users"
        );
        let own = || lists(USERS, GROUPS);
        assert!(
            others_can_write(rights(1001, 0o775, OWN), ME, own),
            "another owner"
        );
        assert!(
            others_can_write(rights(ME, 0o777, OWN), ME, own),
            "all users"
        );
    }

    #[test]
    fn a_group_of_this_user_alone_may_write() {
        assert!(!open(OWN, USERS, GROUPS));
        // The administrator owns the folder.
        assert!(!others_can_write(rights(0, 0o775, OWN), ME, || lists(
            USERS, GROUPS
        )));
        // The user is listed as a member.
        assert!(!open(OWN, USERS, "sam:x:1000:sam\n"));
        // A second name with the same number is the same user.
        let users = format!("{USERS}sam2:x:1000:1000::/home/sam:/bin/sh\n");
        assert!(!open(OWN, &users, "sam:x:1000:sam2,sam\n"));
    }

    #[test]
    fn a_group_with_a_second_member_may_not_write() {
        for members in ["bob", "sam,bob", "bob,sam", " sam"] {
            let groups = format!("sam:x:1000:{members}\n");
            assert!(open(OWN, USERS, &groups), "{members}");
        }
    }

    #[test]
    fn a_group_that_another_user_has_as_primary_group_may_not_write() {
        let users = format!("{USERS}eve:x:1002:1000::/home/eve:/bin/sh\n");
        assert!(open(OWN, &users, GROUPS));
    }

    #[test]
    fn a_group_that_is_not_the_primary_group_may_not_write() {
        // It has the name of the user and no member, but the user has another primary
        // group.
        let users = "sam:x:1000:100::/home/sam:/bin/sh\n";
        assert!(open(OWN, users, "sam:x:1000:\nusers:x:100:\n"));
        assert!(open(50, USERS, GROUPS), "a group that others are in");
        assert!(open(0, USERS, GROUPS), "the group of the administrator");
    }

    #[test]
    fn a_group_with_another_name_may_not_write() {
        assert!(open(OWN, USERS, "team:x:1000:\n"));
        assert!(open(OWN, USERS, "Sam:x:1000:\n"));
    }

    #[test]
    fn a_user_or_a_group_that_is_not_there_refuses() {
        assert!(open(OWN, "bob:x:1001:1001::/home/bob:/bin/sh\n", GROUPS));
        assert!(open(OWN, "", GROUPS));
        assert!(open(OWN, USERS, "bob:x:1001:\n"));
        assert!(open(OWN, USERS, ""));
    }

    #[test]
    fn a_name_or_a_number_that_says_two_things_refuses() {
        for extra in [
            // One name with two numbers.
            "sam:x:1003:1003::/home/sam:/bin/sh\n",
            // One number with two primary groups.
            "sam2:x:1000:1001::/home/sam:/bin/sh\n",
        ] {
            assert!(open(OWN, &format!("{USERS}{extra}"), GROUPS), "{extra}");
        }
        for extra in [
            // One number with two names, and one name with two numbers.
            "team:x:1000:\n",
            "sam:x:1004:\n",
            // A second line of the group with another member.
            "sam:x:1000:bob\n",
        ] {
            assert!(open(OWN, USERS, &format!("{GROUPS}{extra}")), "{extra}");
        }
    }

    #[test]
    fn a_line_that_does_not_parse_refuses() {
        for bad in [
            "eve:x:1002:1002\n",
            "eve:x:1002:1002::/home/eve:/bin/sh:more\n",
            "eve:x:+1002:1002::/home/eve:/bin/sh\n",
            "eve:x:1002::/home/eve:/bin/sh:\n",
            "eve:x:4294967296:1002::/home/eve:/bin/sh\n",
            ":x:1002:1002::/home/eve:/bin/sh\n",
            // The users of a network directory come in here.
            "+::::::\n",
            "+@admins:x:1002:1002:::\n",
            " \n",
        ] {
            assert!(open(OWN, &format!("{USERS}{bad}"), GROUPS), "{bad:?}");
        }
        for bad in [
            "team:x:60\n",
            "team:x:60::more\n",
            "team:x:sixty:\n",
            ":x:60:\n",
            "+:::\n",
        ] {
            assert!(open(OWN, USERS, &format!("{GROUPS}{bad}")), "{bad:?}");
        }
    }

    #[test]
    fn a_folder_with_an_access_list_may_not_be_written_by_a_group() {
        let with_list = || {
            let mut lists = lists(USERS, GROUPS);
            lists.iter_mut().for_each(|lists| lists.access_list = true);
            lists
        };
        assert!(others_can_write(rights(ME, 0o775, OWN), ME, with_list));
        // What can not be read at all.
        assert!(others_can_write(rights(ME, 0o775, OWN), ME, || None));
    }

    #[test]
    fn only_no_such_list_means_that_a_folder_has_none() {
        assert_eq!(has_list(Ok(44)), Some(true));
        assert_eq!(has_list(Err(Errno::NODATA)), Some(false));
        assert_eq!(has_list(Err(Errno::NOTSUP)), Some(false));
        for other in [
            Errno::ACCESS,
            Errno::PERM,
            Errno::IO,
            Errno::NOENT,
            Errno::NOSYS,
        ] {
            assert_eq!(has_list(Err(other)), None, "{other}");
        }
    }

    #[test]
    fn a_list_of_the_system_is_read_whole_or_not_at_all() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("group");
        fs::write(&file, GROUPS).unwrap();
        assert_eq!(account_list(&file).as_deref(), Some(GROUPS));
        fs::write(&file, vec![b'#'; MAX_ACCOUNT_BYTES as usize + 1]).unwrap();
        assert_eq!(account_list(&file), None, "too large");
        fs::write(&file, b"sam:x:1000:\xff\n").unwrap();
        assert_eq!(account_list(&file), None, "not text");
        assert_eq!(account_list(&scratch.path().join("none")), None);
        assert_eq!(account_list(scratch.path()), None, "a folder");
    }

    #[test]
    fn the_refusal_names_one_command_that_repairs_the_folder() {
        let refusal = |folder: &str, owner| {
            AutostartError::Writable {
                folder: folder.into(),
                owner,
            }
            .to_string()
        };
        let mine = refusal("/home/sam/my notes", FolderOwner::Me);
        assert_eq!(
            mine,
            "another user can possibly write the folder /home/sam/my notes, so nothing is \
             registered. Run chmod go-w \"/home/sam/my notes\" to repair this"
        );
        let admin = refusal("/srv/my notes", FolderOwner::Administrator);
        assert!(
            admin.ends_with("Run sudo chmod go-w \"/srv/my notes\" to repair this"),
            "{admin}"
        );
        // No shell can quote this name.
        let unquoted = refusal("/home/sam/$x", FolderOwner::Me);
        assert!(
            !unquoted.contains("chmod")
                && unquoted.ends_with(
                    "Take the write right of the group and of all users away from this folder"
                ),
            "{unquoted}"
        );
        let other = refusal("/home/bob/my notes", FolderOwner::Other);
        assert_eq!(
            other,
            "another user owns the folder /home/bob/my notes, so nothing is registered"
        );
    }

    #[test]
    fn the_owner_of_a_folder_is_this_user_the_administrator_or_another() {
        assert_eq!(folder_owner(ME, ME), FolderOwner::Me);
        assert_eq!(folder_owner(0, ME), FolderOwner::Administrator);
        assert_eq!(folder_owner(0, 0), FolderOwner::Me);
        assert_eq!(folder_owner(1001, ME), FolderOwner::Other);
    }

    /// A new folder with this mode, at its canonical path.
    #[cfg(target_os = "linux")]
    fn made(scratch: &tempfile::TempDir, mode: u32) -> std::path::PathBuf {
        let folder = fs::canonicalize(scratch.path()).unwrap().join("open");
        fs::create_dir(&folder).unwrap();
        set_mode(&folder, mode);
        folder
    }

    #[cfg(target_os = "linux")]
    fn set_mode(folder: &Path, mode: u32) {
        fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_folder_that_a_group_can_write_is_judged_by_the_account() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = made(&scratch, 0o775);
        let me = rustix::process::geteuid().as_raw().to_string();
        let gid = fs::metadata(&folder).unwrap().gid().to_string();

        // What the rule must say for this account, found in another way.
        let rows = |file: &str| -> Vec<Vec<String>> {
            fs::read_to_string(file)
                .unwrap()
                .lines()
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(|line| line.split(':').map(str::to_owned).collect())
                .collect()
        };
        let (users, groups) = (rows("/etc/passwd"), rows("/etc/group"));
        let name = users
            .iter()
            .find(|row| row[2] == me)
            .map(|row| row[0].clone());
        let primary = users.iter().all(|row| (row[2] == me) == (row[3] == gid));
        let group: Vec<_> = groups.iter().filter(|row| row[2] == gid).collect();
        let alone = name.as_ref().is_some_and(|name| {
            !group.is_empty()
                && group
                    .iter()
                    .all(|row| row[0] == *name && (row[3].is_empty() || row[3] == *name))
        });
        let own = primary && alone;

        let said = closed_to_others(&folder);
        assert_eq!(
            said.is_ok(),
            own,
            "user {me} ({name:?}), group {gid}: {group:?}; the primary group of this user \
             alone: {primary}; said {said:?}"
        );
        // Control: what `chmod go-w` leaves passes.
        set_mode(&folder, 0o755);
        closed_to_others(&folder).unwrap();
    }

    /// An access list that lets the user `other` write, in the form that the system keeps:
    /// the version, then the tag, the rights and the number of each entry.
    #[cfg(target_os = "linux")]
    fn a_list_that_names(other: u32) -> Vec<u8> {
        const NONE: u32 = u32::MAX;
        let mut list = 2u32.to_le_bytes().to_vec();
        // The owner, the named user, the group, the mask and all users.
        for (tag, rights, number) in [
            (0x01u16, 7u16, NONE),
            (0x02, 7, other),
            (0x04, 5, NONE),
            (0x10, 7, NONE),
            (0x20, 5, NONE),
        ] {
            list.extend_from_slice(&tag.to_le_bytes());
            list.extend_from_slice(&rights.to_le_bytes());
            list.extend_from_slice(&number.to_le_bytes());
        }
        list
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_access_list_refuses_and_chmod_repairs_it() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = made(&scratch, 0o755);
        let other = rustix::process::geteuid().as_raw() + 1;
        rustix::fs::setxattr(
            &folder,
            "system.posix_acl_access",
            &a_list_that_names(other),
            rustix::fs::XattrFlags::empty(),
        )
        .expect("the file system of the temporary files keeps access lists");
        let mode = fs::metadata(&folder).unwrap().mode() & 0o7777;
        assert_eq!(mode, 0o775, "the group bits show the mask");
        assert_eq!(access_list(&folder), Some(true));
        let error = closed_to_others(&folder).unwrap_err();
        assert!(matches!(error, AutostartError::Writable { .. }), "{error}");
        // What `chmod go-w` does: it takes the write right out of the mask.
        set_mode(&folder, mode & !0o022);
        assert_eq!(access_list(&folder), Some(true));
        closed_to_others(&folder).unwrap();
    }
}
