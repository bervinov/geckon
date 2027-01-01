//! Lists of folders: how they are read from the Mac and given to Linux in parts. A folder can change while it is read.

use super::*;

/// A folder list that has been started: a large one does not fit into one answer.
pub(super) struct Listing {
    pub(super) node: u64,
    /// The place of the next entry: the number of the list and the position in it.
    offset: u64,
    pub(super) dir: OwnedFd,
    /// Whether to ask how many times each file was changed.
    counted: bool,
    records: Box<[u64; 8192]>,
    /// Taken before reading records.
    sample: Sample,
    /// And how many of our changes had been finished by then.
    edits: u64,
    position: usize,
    left: usize,
    /// Names that Linux has already got from the previous list.
    skip: HashSet<u64>,
}

/// A getattrlistbulk entry: macOS sets the order of the fields, alignment is 4 bytes.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Record {
    length: u32,
    returned: libc::attribute_set_t,
    error: u32,
    name: libc::attrreference_t,
    facts: Facts,
    // then how many times the file was changed, if this was asked, and `Tail`
}

/// What macOS tells about a file.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub(super) struct Facts {
    dev: i32,
    kind: u32,
    times: [libc::timespec; 3],
    mode: u32,
    flags: u32,
}

/// And the rest: it comes after the count of edits.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub(super) struct Tail {
    ino: u64,
    rest: [u32; 9],
}

impl Tail {
    pub(super) const DIR: u32 = libc::ATTR_DIR_ENTRYCOUNT
        | libc::ATTR_DIR_MOUNTSTATUS
        | libc::ATTR_DIR_ALLOCSIZE
        | libc::ATTR_DIR_IOBLOCKSIZE
        | libc::ATTR_DIR_DATALENGTH;
    pub(super) const FILE: u32 = libc::ATTR_FILE_LINKCOUNT
        | libc::ATTR_FILE_ALLOCSIZE
        | libc::ATTR_FILE_IOBLOCKSIZE
        | libc::ATTR_FILE_DEVTYPE
        | libc::ATTR_FILE_DATALENGTH
        | libc::ATTR_FILE_DATAALLOCSIZE;
}

impl Facts {
    pub(super) const COMMON: u32 = libc::ATTR_CMN_DEVID
        | libc::ATTR_CMN_OBJTYPE
        | libc::ATTR_CMN_MODTIME
        | libc::ATTR_CMN_CHGTIME
        | libc::ATTR_CMN_ACCTIME
        | libc::ATTR_CMN_ACCESSMASK
        | libc::ATTR_CMN_FLAGS
        | libc::ATTR_CMN_FILEID;

    fn kind(&self) -> u8 {
        *[libc::DT_UNKNOWN, libc::DT_REG, libc::DT_DIR, libc::DT_BLK, libc::DT_CHR, libc::DT_LNK, libc::DT_SOCK, libc::DT_FIFO]
            .get(self.kind as usize)
            .unwrap_or(&libc::DT_UNKNOWN)
    }

    /// The same as lstat would return, if the details are complete.
    pub(super) fn stat(&self, tail: Tail, returned: libc::attribute_set_t) -> Option<stat> {
        const FIRMLINK: u32 = 0x0080_0000;
        let is_dir = self.kind() == libc::DT_DIR;
        let complete = if is_dir { returned.dirattr == Tail::DIR } else { returned.fileattr == Tail::FILE };
        let rest = tail.rest;
        let long = |i: usize| u64::from(rest[i]) as i64 | (u64::from(rest[i + 1]) << 32) as i64;
        if returned.commonattr & Self::COMMON != Self::COMMON || !complete || self.flags & FIRMLINK != 0 || is_dir && rest[1] != 0 {
            return None;
        }
        // SAFETY: a structure of numbers, zeros are fine for it.
        let mut st: stat = unsafe { zeroed() };
        let [modified, changed, accessed] = self.times;
        st.st_dev = self.dev;
        st.st_ino = tail.ino;
        st.st_mode = u16::from(self.kind()) << 12 | self.mode as u16 & 0o7777;
        st.st_flags = self.flags;
        (st.st_mtime, st.st_mtime_nsec) = (modified.tv_sec, modified.tv_nsec);
        (st.st_ctime, st.st_ctime_nsec) = (changed.tv_sec, changed.tv_nsec);
        (st.st_atime, st.st_atime_nsec) = (accessed.tv_sec, accessed.tv_nsec);
        if is_dir {
            st.st_nlink = (rest[0] + 2).min(u16::MAX.into()) as u16;
            (st.st_blocks, st.st_blksize, st.st_size) = (long(2) / 512, rest[4] as i32, long(5));
        } else {
            st.st_nlink = rest[0] as u16;
            (st.st_blocks, st.st_blksize, st.st_size) = (long(1) / 512, rest[3] as i32, long(5));
        }
        Some(st)
    }
}

/// A record of the list, taken apart.
struct Item<'a> {
    facts: Facts,
    /// The same as lstat would return, if the details are complete.
    st: Option<stat>,
    /// How often the contents of the file have changed, if the disk counts that. 0: the file is mapped, and there is no count.
    count: Option<u32>,
    ino: u64,
    name: &'a [u8],
    /// Where the next record is.
    next: usize,
}

impl Listing {
    /// Reads the next part of the folder. False means that it is over.
    fn fill(&mut self) -> Res<bool> {
        const ERROR: u32 = 0x2000_0000; // ATTR_CMN_ERROR
        let mut wanted = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS | ERROR | libc::ATTR_CMN_NAME | Facts::COMMON,
            volattr: 0,
            dirattr: Tail::DIR,
            fileattr: Tail::FILE,
            forkattr: 0,
        };
        let mut options = libc::FSOPT_PACK_INVAL_ATTRS;
        if self.counted {
            wanted.commonattr |= libc::ATTR_CMN_GEN_COUNT;
            options |= libc::FSOPT_ATTR_CMN_EXTENDED;
        }
        // SAFETY: `wanted` lives longer than the call, and macOS writes not past the end of `records`.
        let count = unsafe {
            libc::getattrlistbulk(
                self.dir.as_raw_fd(),
                (&raw mut wanted).cast(),
                self.records.as_mut_ptr().cast(),
                size_of_val(&*self.records),
                options.into(),
            )
        };
        check(count)?;
        (self.position, self.left) = (0, count as usize);
        Ok(count > 0)
    }

    /// The current record.
    fn record(&self) -> Res<Item<'_>> {
        // SAFETY: the same bytes, only not split into eights: for u8 any place and any value is fine.
        let bytes = unsafe { std::slice::from_raw_parts(self.records.as_ptr().cast::<u8>(), size_of_val(&*self.records)) };
        const LONGEST: usize = size_of::<Record>() + size_of::<u32>() + size_of::<Tail>();
        let bytes = bytes.get(self.position..).filter(|bytes| bytes.len() >= LONGEST).ok_or(libc::EIO)?;
        // SAFETY: there are enough bytes for the whole record with the count, the line above has checked it, and it is made of numbers.
        let (record, count, tail) = unsafe {
            let after = bytes.as_ptr().add(size_of::<Record>());
            let count = self.counted.then(|| read_unaligned::<u32>(after.cast()));
            let tail: Tail = read_unaligned(after.add(size_of_val(&count.unwrap_or(0)) * usize::from(self.counted)).cast());
            (read_unaligned::<Record>(bytes.as_ptr().cast()), count, tail)
        };
        let (reference, returned, facts) = (record.name, record.returned, record.facts);
        let start = std::mem::offset_of!(Record, name) + reference.attr_dataoffset as usize;
        let name = bytes.get(start..start + (reference.attr_length as usize).max(1) - 1).ok_or(libc::EIO)?;
        Ok(Item {
            facts,
            st: if record.error == 0 { facts.stat(tail, returned) } else { None },
            count: count.filter(|_| returned.commonattr & libc::ATTR_CMN_GEN_COUNT != 0),
            ino: tail.ino,
            name,
            next: self.position + record.length as usize,
        })
    }
}

/// The name and everything macOS knows about the file.
type Named = (Box<[u8]>, stat);

/// Adds a name to the folder list if there is room for it.
pub(super) fn add(out: &mut Vec<u8>, limit: usize, entry: Option<EntryOut>, ino: u64, off: u64, kind: u8, name: &[u8]) -> bool {
    let prefix = if entry.is_some() { size_of::<EntryOut>() } else { 0 };
    if out.len() + prefix + size_of::<Dirent>() + name.len().next_multiple_of(8) > limit {
        return false;
    }
    if let Some(entry) = &entry {
        out.extend_from_slice(bytes_of(entry));
    }
    out.extend_from_slice(bytes_of(&Dirent { ino, off, namelen: name.len() as u32, kind: kind.into() }));
    out.extend_from_slice(name);
    out.resize(out.len().next_multiple_of(8), 0);
    true
}

impl Share {
    /// A folder list, for `plus` together with all details of the files.
    pub(super) fn readdir(&self, id: u64, args: ReadIn, plus: bool, out: &mut Vec<u8>) -> Res<()> {
        let dir = self.dir(id)?;
        if args.offset == 0 && args.padding != 0 && self.is_empty(&dir) {
            for (off, name) in [(1, "."), (2, "..")] {
                add(out, args.size as usize, plus.then(EntryOut::default), dir.key.ino, off, libc::DT_DIR, name.as_bytes());
            }
            out.resize(out.len() + size_of::<EntryOut>() + size_of::<Dirent>(), 0);
            return Ok(());
        }
        let mut listing = self.listing(id, args.offset)?;
        // The driver asks to mark the end of the folder, so as not to send one more request for it.
        let marker = if args.padding != 0 { size_of::<EntryOut>() + size_of::<Dirent>() } else { 0 };
        let limit = (args.size as usize).checked_sub(marker).ok_or(libc::EINVAL)?;
        let mut path = Name::new(dir.key, c"")?;
        let first = args.offset == 0;
        let (mut small, mut given) = (Vec::new(), Vec::new());
        // What is left of the last reading is older than this request. If we have changed anything since, we ask macOS again.
        let mut stale = listing.left > 0 && listing.edits != EDITS.load(SeqCst);

        let done = loop {
            let index = listing.offset as u32;
            if index < 2 {
                let name = if index == 0 { "." } else { ".." };
                let entry = plus.then(EntryOut::default);
                if !add(out, limit, entry, dir.key.ino, listing.offset + 1, libc::DT_DIR, name.as_bytes()) {
                    break false;
                }
                listing.offset += 1;
                continue;
            }
            if listing.left == 0 {
                stale = false;
                if !self.fill(&mut listing)? {
                    if marker != 0 {
                        out.resize(out.len() + marker, 0);
                    }
                    break true;
                }
            }
            let Item { facts, st, count, ino, name, next } = listing.record()?;
            let mut sum = Fast::default();
            sum.write(name);
            if listing.skip.contains(&sum.finish()) {
                (listing.position, listing.left) = (next, listing.left - 1);
                continue;
            }
            let prefix = if plus { size_of::<EntryOut>() } else { 0 };
            if out.len() + prefix + size_of::<Dirent>() + name.len().next_multiple_of(8) > limit {
                break false;
            }
            let (mut entry, mut kind) = (None, facts.kind());
            if distant::is_point(dir.key, name) {
                entry = plus.then(EntryOut::default); // let Linux ask if it needs to: the server may be gone
            } else if plus || facts.flags & MARK != 0 {
                path.set(name)?;
                let place = Place::Path(path.path());
                // It is simpler to ask separately about a mount point and a file with a special mode.
                let st = st.filter(|_| !stale);
                let count = count.filter(|_| st.is_some());
                let st = st.map_or_else(|| self.within(&dir, path.name(), |p| Place::Path(p).stat()), Ok);
                if facts.flags & MARK != 0 {
                    let special = Owner::read(&place).mode.filter(|&mode| is_special(mode));
                    kind = special.map_or(kind, |mode| (mode >> 12 & 15) as u8);
                }
                if plus {
                    let found = |st| self.entry(&dir, path.name(), &listing.sample, &st, count, &place);
                    entry = Some(st.map_or_else(|_| EntryOut::default(), found));
                }
                let ordinary = |attr: &Attr| facts.kind() == libc::DT_REG && (1..=SMALL as u64).contains(&attr.size);
                small.extend(entry.filter(|entry| ordinary(&entry.attr)).map(|entry| entry.nodeid));
            }
            add(out, limit, entry, ino, listing.offset + 1, kind, name);
            given.push(sum.finish());
            listing.position = next;
            listing.left -= 1;
            listing.offset += 1;
        };
        if plus && dir.watched != 0 {
            self.listed(id, first, small);
        }
        self.gave(listing.offset >> 32, given);
        if done {
            return Ok(());
        }

        let old = {
            let mut listings = self.listings.lock().unwrap();
            let old = (listings.len() >= 32).then(|| listings.remove(0));
            listings.push(listing);
            old
        };
        // An abandoned list closes without the lock. A folder of a distant volume may take forever, and all need this thread.
        if let Some(old) = old.filter(|old| self.is_far(old.node)) {
            spawn(move || drop(old));
        }
        Ok(())
    }

    /// A directory that was empty is still empty. To ask this is seven times faster than to open it and to read nothing.
    pub(super) fn is_empty(&self, dir: &Spot) -> bool {
        if dir.kept.is_some() || !self.shard(dir.id).read().unwrap().nodes.get(&dir.id).is_some_and(|node| node.empty) {
            return false;
        }
        self.sample(dir); // Linux will remember the list, even such a one
        let mut wanted = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_FLAGS,
            volattr: 0,
            dirattr: libc::ATTR_DIR_ENTRYCOUNT,
            fileattr: 0,
            forkattr: 0,
        };
        let Ok(path) = Name::new(dir.key, c"") else { return false };
        let mut found = [0u32; 3]; // the size of the answer, the flags, the number of entries
        // SAFETY: the path ends with a zero, `wanted` lives longer than the call, macOS writes no further than the end of `found`.
        let result = unsafe {
            let size = size_of_val(&found);
            libc::getattrlist(path.path().as_ptr(), (&raw mut wanted).cast(), found.as_mut_ptr().cast(), size, libc::FSOPT_NOFOLLOW)
        };
        result == 0 && [found[0], found[1] & heed::DATALESS, found[2]] == [12, 0, 0]
    }

    /// Remembers the names Linux has received: the list continues from them even if the folder changes.
    fn gave(&self, listing: u64, names: Vec<u64>) {
        const MOST: usize = 1 << 17;
        let (lists, total) = &mut *self.given.lock().unwrap();
        *total += names.len();
        lists.entry(listing).or_default().extend(names);
        while lists.len() > 1 && (*total > MOST || lists.len() > 1024) {
            *total -= lists.pop_first().map_or(0, |(_, names)| names.len());
        }
    }

    /// Continues a list that has been started or reads the folder anew.
    fn listing(&self, id: u64, offset: u64) -> Res<Listing> {
        if offset != 0 {
            let mut listings = self.listings.lock().unwrap();
            if let Some(i) = listings.iter().position(|listing| listing.node == id && listing.offset == offset) {
                return Ok(listings.remove(i));
            }
        }
        let number = u64::from(self.next_listing.fetch_add(1, SeqCst) & i32::MAX as u32) << 32;
        let dir = self.node(id)?;
        let mut listing = Listing {
            counted: self.counted && dir.key.dev == self.dev,
            sample: self.sample(&dir),
            edits: 0,
            node: id,
            offset: number,
            dir: self.at(id, |place| place.open(libc::O_RDONLY | libc::O_DIRECTORY))?,
            records: vec![0u64; 8192].into_boxed_slice().try_into().map_err(|_| libc::ENOMEM)?,
            position: 0,
            left: 0,
            skip: HashSet::new(),
        };
        // The folder may have changed since then, so we must skip the same names, not the same number of them.
        let count = (offset as u32).saturating_sub(2) as usize;
        let given = self.given.lock().unwrap().0.get(&(offset >> 32)).and_then(|names| names.get(..count)).map(Vec::from);
        listing.skip = given.iter().flatten().copied().collect();
        for _ in 0..if given.is_some() { 0 } else { count } {
            if listing.left == 0 && !self.fill(&mut listing)? {
                break;
            }
            listing.position = listing.record()?.next;
            listing.left -= 1;
        }
        self.gave(number >> 32, given.unwrap_or_else(|| vec![0; count]));
        listing.offset += offset & u64::from(u32::MAX);
        Ok(listing)
    }

    /// Where the folder is and everything in it. `listing` keeps the list for Linux, this is reading for ourselves.
    pub(super) fn names(&self, id: u64) -> Res<(PathBuf, Vec<Named>)> {
        let mut listing = Listing {
            node: id,
            offset: 0,
            dir: self.at(id, |place| place.open(libc::O_RDONLY | libc::O_DIRECTORY))?,
            records: vec![0u64; 8192].into_boxed_slice().try_into().map_err(|_| libc::ENOMEM)?,
            sample: Sample { changes: 0, ended: 0, parent: 0, messages: 0, looked: 0 },
            edits: 0,
            counted: false,
            position: 0,
            left: 0,
            skip: HashSet::new(),
        };
        let path = heed::path_of(&listing.dir).ok_or(libc::ENOENT)?;
        let (dir, mut names) = (self.node(id)?.key, Vec::new());
        while listing.fill()? {
            while listing.left > 0 {
                let Item { st, name, next, .. } = listing.record()?;
                let ask = || Place::Path(Name::new(dir, &CString::new(name).ok()?).ok()?.path()).stat().ok();
                let st = st.or_else(|| if distant::is_point(dir, name) { None } else { ask() });
                names.extend(st.map(|st| (Box::from(name), st)));
                (listing.position, listing.left) = (next, listing.left - 1);
            }
        }
        Ok((path, names))
    }

    fn fill(&self, listing: &mut Listing) -> Res<bool> {
        listing.edits = EDITS.load(SeqCst);
        listing.sample = self.sample(&self.node(listing.node)?);
        match listing.fill() {
            Err(libc::EACCES) => {
                let dir = Name::new(self.node(listing.node)?.key, c"")?;
                lend(&Place::Path(dir.path()), || listing.fill())
            }
            result => result,
        }
    }
}
