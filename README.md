# SAMTIS

![SAMTIS logo](assets/logo.svg)

SAMTIS (Sparse Access Mount Through Incremental Streaming) shows a remote disk
image as a complete local file right away. You can open it with any tool while
it is still downloading. When a tool reads a part that is not here yet, that
part is fetched first. The rest downloads in the background.

It is made for forensic work: start looking at a 1 TB image on a server now,
not after the whole copy is done.

> SAMTIS is young and changes quickly. Tests on real cases come next.

## What it does

- Shows every image as a read-only file of full size. Nothing is ever written
  to the server.
- Downloads each block once and keeps it. After a stop or a crash it goes on
  from there.
- Works with several images at once, for example disk C and disk D.
- Connects again by itself when the line is lost.
- Says which byte could not be read. It never gives made-up data instead.

## What you need

- Linux with FUSE 3 (the package `fuse3`, for `fusermount3`)
- `ssh` for images on a server

## Install

Download the program and its checksum from the
[newest release](https://github.com/benner/samtis/releases/latest). It is one
file for 64-bit Intel and AMD computers and needs no libraries:

```sh
sha256sum --check samtis-x86_64-linux.sha256
sudo install samtis-x86_64-linux /usr/local/bin/samtis
```

Or build it with Rust 1.95 or newer:

```sh
git clone https://github.com/benner/samtis.git
cd samtis
cargo build --release
```

The program is `target/release/samtis`.

## First image

```sh
samtis serve --folder ~/case-7 sftp://anna@server/evidence/disk_C.img
```

```text
/home/anna/case-7/mount/disk_C.img: 0% is here
disk_C.img: 1% is here
...
disk_C.img: 100% is here
disk_C.img: everything is saved
```

`~/case-7/mount/disk_C.img` can be used from the first line on. In another
terminal:

```sh
mmls ~/case-7/mount/disk_C.img
```

Stop with Ctrl+C. While a program still uses an image, the stop waits for it. A
second Ctrl+C stops at once, and that program gets read errors. Run the same
command again to go on.

### See how far it is

In another terminal:

```sh
samtis control --folder ~/case-7 status
```

```text
disk_C.img: 45% is here, 419.1 of 931.5 GiB
disk_D.img: 100% is here, 120.0 of 120.0 GiB, everything is saved
84 MiB/s, about 1 h 45 min left
```

`status --json` prints the same for scripts, with all sizes in bytes.

Does somebody else need the line for an hour? Pause the background download.
Your tools can still read everything:

```sh
samtis control --folder ~/case-7 pause
samtis control --folder ~/case-7 resume
```

Add file names, like `pause disk_C.img`, to pause only these images. A new start
of `samtis serve` forgets the pause.

`samtis control --folder ~/case-7 stop` does the same as Ctrl+C.

### Addresses

- `sftp://server/evidence/disk_C.img` is a file on a server. Write a space as
  `%20`.
- `sftp://anna@server:2222/evidence/disk_C.img` is the same with a user and a
  port.
- `file:///evidence/disk_C.img` is a local file, for example on a slow network
  disk.

Give several addresses to get several images. Their file names must differ. All
files of one server share one `ssh` connection, so a set of 176 files is fine
too.

For many files, write the addresses to a text file, one per line:

```text
# laptop, disk C
sftp://laptop/F:/case-7/disk_C.ad1
sftp://laptop/F:/case-7/disk_C.ad2
```

```sh
samtis serve --folder ~/case-7 --list ~/case-7-files
```

Empty lines and lines that start with `#` are skipped.

SAMTIS uses your own `ssh`, so its config, keys and jump hosts work as usual. It
never asks for a password: `ssh anna@server` must work without one first, with a
key or an agent.

For a server that needs its own settings, write them to a file and leave your
`~/.ssh/config` as it is:

```text
Host laptop
    HostName 127.0.0.1
    Port 42201
    User anna
    ProxyJump anna@jumpserver
    HostKeyAlias laptop
    UserKnownHostsFile /home/anna/case-7-known-hosts
```

```sh
samtis serve --folder ~/case-7 --ssh-config ~/case-7-ssh sftp://laptop/F:/disk.img
```

`ssh` then reads only this file. Try it first with
`ssh -F ~/case-7-ssh laptop`.

### Use a copy you already have

You started a copy with another program and it stopped at 60%? Take it over, so
that only the rest is downloaded:

```sh
samtis import --folder ~/case-7 --from ~/old/disk_C.img \
    sftp://anna@server/evidence/disk_C.img
```

Then start `samtis serve` with the same folder and address. The copy must be the
front part of the image, or all of it. It is not changed, so both need space on
the disk.

Before the import, up to 16 blocks from the whole copy are compared with the
server. This shows that it is the same image, not that every byte is right.

Zeros in a copy can be a gap that another program left. So a block of 64 KiB is
not taken over when it begins or ends with a zero byte, or has an empty
512-byte sector inside. Such blocks are downloaded again. For a disk image with
much empty space that can be a large part.

### Leave room on the line for others

```sh
samtis serve --folder ~/case-7 --speed-limit 2 \
    sftp://anna@server/evidence/disk_C.img
```

The background download then takes at most 2 MiB per second, for all images
together. What your tools read is not limited and not counted. To change the
limit, stop SAMTIS and start it again, it goes on where it was.

### Check the finished file

After `everything is saved`, stop `samtis serve` and get the checksums:

```sh
samtis verify --folder ~/case-7 --expect 9f86d081... disk_C.img
```

```text
disk_C.img: SHA-256 9f86d081...
disk_C.img: SHA-1   a94a8fe5...
disk_C.img: MD5     098f6bcd...
disk_C.img: SHA-256 is as expected
```

`--expect` is optional and takes any of the three kinds. When the value
differs, the exit code is 1. An unfinished image is refused. The server is not
needed.

This proves that every byte is right only when the expected value was made from
the original, for example with `sha256sum` on the server, or with
`Get-FileHash` on Windows.

### When the original changes

SAMTIS compares the size and the time of the last change: at the start, after
every lost line, once a minute and before a file gets its final name. A change
that keeps both is not noticed, so it is best when nobody writes to the image.

Sometimes only the time is different, for example after the image was moved to
another disk. When you are sure that it is the same image, start with
`--accept-changed-files` to go on with the saved data. It is needed at every
start with that folder.

## Open the partitions inside

This needs root, and root may not read the images by default. Add the line
`user_allow_other` to `/etc/fuse.conf` once, then start with `--allow-root`:

```sh
samtis serve --folder ~/case-7 --allow-root sftp://anna@server/evidence/disk_C.img
```

In another terminal:

```sh
sudo losetup --find --show --read-only --partscan ~/case-7/mount/disk_C.img
sudo mkdir --parents /mnt/disk_C
sudo mount --types ntfs3 --options ro /dev/loop0p1 /mnt/disk_C
```

`losetup` prints the name of the device. Use it in place of `/dev/loop0`.

When done:

```sh
sudo umount /mnt/disk_C
sudo losetup --detach /dev/loop0
```

## When something goes wrong

- `server: no connection, next try in 8 s`: nothing to do, it goes on trying. The
  reason is at the end of the line. The message is about all files of that
  server.
- `disk_C.img: cannot be opened, next try in 8 s`: the server answers, but this
  file is gone or not readable. The other files go on.
- `the source does not deliver the data at byte ...`: reads of that place fail.
  The block is tried once more at the end.
- `the original was changed`: somebody wrote to the remote file, so parts of the
  old and the new version could mix. SAMTIS stops with this image, the others go
  on. Use a new folder to start with the new version.
- `cannot save data`: the local disk is full or broken. Make space and start
  again.
- `disk space is low, the background download waits`: less than 40 GiB are free.
  Your tools can still read everything. Make space, and the download goes on by
  itself, or start with a smaller limit, for example `--keep-free 5`.
- `another samtis uses ...`: one folder is for one running SAMTIS. Stop the
  other one or choose another folder.

When the line is lost, a read of missing data fails after 60 seconds. With
`--on-line-loss wait` it waits until the line is back. This is better for long
jobs, but the tool hangs for that time.

## What is on the disk

```text
case-7/
├── data/
│   ├── disk_C.img.map       which blocks are here
│   ├── disk_C.img.partial   the data, not complete yet
│   ├── disk_D.img           the data, complete and read-only
│   ├── disk_D.img.map
│   ├── control.socket       for samtis control, only while SAMTIS runs
│   └── lock
└── mount/
    ├── disk_C.img           the files for your tools
    └── disk_D.img
```

Only you can read `data`. `ls` shows the full size of the image from the start,
but the file takes only the space of the downloaded part, see `du`. Blocks full
of zeros take no space.

Do not use a `.partial` file directly: missing parts look like zeros there. When
the last block is saved, the file loses this ending and becomes read-only. Then
any tool can use it without SAMTIS. An image with unreadable places stays
`.partial`.

If a file with the final name is already in `data`, it is not overwritten, and
SAMTIS does not start. If it appears during the download, you see `cannot save
data` at the end, and the last part of the image cannot be read. Nothing is
lost: move that file away and start again.

## What it cannot do yet

- Read a disk like `/dev/sda` over sftp, only files
- Join split images (`disk.001`, `disk.002`)
- Download over https

## Development

```sh
cargo test --workspace
```

All decisions about what to fetch, save and answer are in `samtis-core`, which
has no clock, network or disk. `samtis-simulator` runs it 1,000 times with
random delays, lost lines, crashes and bad answers. If a run fails, its number
repeats it exactly.

| Crate | Job |
| --- | --- |
| `samtis` | The command line |
| `samtis-core` | Decides what to fetch, save and answer |
| `samtis-engine` | Runs the core with a real clock and threads |
| `samtis-sftp` | Reads files from a server through `ssh` |
| `samtis-store` | Keeps the data and the block map on the disk |
| `samtis-mount` | Shows the images as files through FUSE |
| `samtis-simulator` | Tests the core in a made-up world |

## Licence

MIT, see [LICENSE](LICENSE).
