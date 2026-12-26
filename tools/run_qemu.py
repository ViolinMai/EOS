#!/usr/bin/env python3
"""EOS Builder & QEMU Runner."""

import argparse
import io
import os
import shutil
import struct
import subprocess
import sys
import tarfile
import time
import urllib.request

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KERNEL_DIR = os.path.join(REPO_ROOT, "kernel")
USERSPACE_DIR = os.path.join(REPO_ROOT, "userspace")
BOOT_DIR = os.path.join(REPO_ROOT, "boot")
HOST_DIR = os.path.join(REPO_ROOT, "host")
TARGET_DIR = os.path.join(REPO_ROOT, "target")
LIMINE_CONF = os.path.join(BOOT_DIR, "limine.conf")

LIMINE_BOOTX64_URL = "https://raw.githubusercontent.com/limine-bootloader/limine/v10.x-binary/BOOTX64.EFI"

USER_CARGO_DIR = os.path.expanduser("~/.cargo/bin")
if USER_CARGO_DIR not in os.environ.get("PATH", ""):
    os.environ["PATH"] = USER_CARGO_DIR + os.pathsep + os.environ.get("PATH", "")

CARGO_BIN = shutil.which("cargo") or (
    os.path.join(USER_CARGO_DIR, "cargo.exe") if os.name == "nt" else os.path.join(USER_CARGO_DIR, "cargo")
)

if os.name == "nt":
    QEMU_DEFAULT_DIR = r"C:\Program Files\qemu"
    if os.path.exists(QEMU_DEFAULT_DIR) and QEMU_DEFAULT_DIR not in os.environ.get("PATH", ""):
        os.environ["PATH"] = QEMU_DEFAULT_DIR + os.pathsep + os.environ.get("PATH", "")
    QEMU_EXE = shutil.which("qemu-system-x86_64") or os.path.join(QEMU_DEFAULT_DIR, "qemu-system-x86_64.exe")
else:
    QEMU_EXE = shutil.which("qemu-system-x86_64") or "/usr/bin/qemu-system-x86_64"


def default_share_dir():
    if os.name == "nt":
        return r"C:\EOS_SHARE"
    linux_primary_share = "/mnt/storage/delete/EOS_SHARE"
    return linux_primary_share if os.path.exists(os.path.dirname(linux_primary_share)) else os.path.join(TARGET_DIR, "EOS_SHARE")


def lfn_checksum(short_name_bytes):
    chk = 0
    for b in short_name_bytes:
        chk = (((chk & 1) << 7) + (chk >> 1) + b) & 0xFF
    return chk


def make_lfn_entry(order, long_name_slice, checksum, is_last=False):
    chars = [ord(c) for c in long_name_slice]
    while len(chars) < 13:
        chars.append(0xFFFF if len(chars) > len(long_name_slice) else 0x0000)
    entry = bytearray(32)
    entry[0] = (order | 0x40) if is_last else order
    struct.pack_into("<5H", entry, 1, *chars[0:5])
    entry[11] = 0x0F
    entry[12] = 0x00
    entry[13] = checksum
    struct.pack_into("<6H", entry, 14, *chars[5:11])
    struct.pack_into("<H", entry, 26, 0)
    struct.pack_into("<2H", entry, 28, *chars[11:13])
    return entry


def build_userspace_app(baremetal=False):
    cmd = [CARGO_BIN, "build", "--release", "--target", "x86_64-unknown-linux-musl"]
    if baremetal:
        cmd += ["--features", "baremetal"]
    env = os.environ.copy()
    env.pop("RUSTFLAGS", None)
    print(f"[*] Executing Cargo Build for Userspace ({USERSPACE_DIR}): {' '.join(cmd)}")
    res = subprocess.run(cmd, cwd=USERSPACE_DIR, shell=(os.name == "nt"), env=env)
    if res.returncode != 0:
        return None
    bin_path = os.path.join(USERSPACE_DIR, "target", "x86_64-unknown-linux-musl", "release", "user_app")
    if os.path.exists(bin_path):
        with open(bin_path, "rb") as f:
            return f.read()
    return None


def build_kernel(baremetal=False):
    cmd = [CARGO_BIN, "build", "--release", "-Z", "build-std=core,alloc"]
    if baremetal:
        cmd += ["--features", "baremetal"]
    env = os.environ.copy()
    env.pop("RUSTFLAGS", None)
    print(f"[*] Building EOS Kernel ({KERNEL_DIR}): {' '.join(cmd)}")
    res = subprocess.run(cmd, cwd=KERNEL_DIR, shell=(os.name == "nt"), env=env)
    return res.returncode == 0


def create_demo_tar(user_elf_data):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        def add_file(name, data):
            ti = tarfile.TarInfo(name=name)
            ti.size = len(data)
            tar.addfile(ti, io.BytesIO(data))

        add_file("readme.txt", b"Welcome to EOS Kernel!\r\nThis file is read from TarFS.\r\n")
        if user_elf_data:
            add_file("user_app.elf", user_elf_data)

        png_magic = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\rIDAT\x08\x1d\x01\x05\x00\xfa\xff\x89P\x4E\x47\x00\x00\x00\x00IEND\xaeB`\x82"
        add_file("sample.png", png_magic)

    return buf.getvalue()


def make_uefi_fat32_disk(img_path, files):
    # On Linux with mtools/dosfstools, produce a strictly valid FAT32 boot image
    # that OVMF boots directly as disk0 (avoids <65525 cluster & cross-link bugs).
    if os.name != "nt" and shutil.which("mkfs.vfat") and shutil.which("mcopy") and shutil.which("mmd"):
        import tempfile
        if os.path.exists(img_path):
            os.remove(img_path)
        subprocess.run(["truncate", "-s", "128M", img_path], check=True)
        subprocess.run(["mkfs.vfat", "-F", "32", "-s", "2", "-n", "EOS_BOOT", img_path], stdout=subprocess.DEVNULL, check=True)
        subprocess.run(["mmd", "-i", img_path, "::/EFI", "::/EFI/BOOT"], check=True)
        with tempfile.TemporaryDirectory(prefix="eos_boot_") as tmp:
            mapping = {
                "EOS": "::/EOS",
                "initrd.tar": "::/INITRD.TAR",
                "limine.conf": "::/limine.conf",
                "BOOTX64.EFI": "::/EFI/BOOT/BOOTX64.EFI",
            }
            for name, dst in mapping.items():
                p = os.path.join(tmp, name)
                with open(p, "wb") as f:
                    f.write(files[name])
                subprocess.run(["mcopy", "-o", "-i", img_path, p, dst], check=True)
            # Also place limine.conf next to BOOTX64.EFI
            subprocess.run(["mcopy", "-o", "-i", img_path, os.path.join(tmp, "limine.conf"), "::/EFI/BOOT/limine.conf"], check=True)
            nsh = os.path.join(tmp, "startup.nsh")
            with open(nsh, "wb") as f:
                f.write(b"\\EFI\\BOOT\\BOOTX64.EFI\r\n")
            subprocess.run(["mcopy", "-o", "-i", img_path, nsh, "::/startup.nsh"], check=True)
        return

    SECTOR_SIZE = 512
    SECTORS_PER_CLUSTER = 2
    CLUSTER_SIZE = SECTORS_PER_CLUSTER * SECTOR_SIZE
    RESERVED_SECTORS = 32
    NUM_FATS = 2
    TOTAL_SECTORS = 131072
    FAT_SIZE_SECTORS = 1024
    ROOT_CLUSTER = 2

    disk = bytearray(TOTAL_SECTORS * SECTOR_SIZE)

    vbr = bytearray(SECTOR_SIZE)
    vbr[0:3] = b"\xEB\x58\x90"
    vbr[3:11] = b"MSWIN4.1"
    struct.pack_into("<H", vbr, 11, SECTOR_SIZE)
    vbr[13] = SECTORS_PER_CLUSTER
    struct.pack_into("<H", vbr, 14, RESERVED_SECTORS)
    vbr[16] = NUM_FATS
    struct.pack_into("<H", vbr, 17, 0)
    struct.pack_into("<H", vbr, 19, 0)
    vbr[21] = 0xF8
    struct.pack_into("<H", vbr, 22, 0)
    struct.pack_into("<H", vbr, 24, 32)
    struct.pack_into("<H", vbr, 26, 64)
    struct.pack_into("<I", vbr, 28, 0)
    struct.pack_into("<I", vbr, 32, TOTAL_SECTORS)
    struct.pack_into("<I", vbr, 36, FAT_SIZE_SECTORS)
    struct.pack_into("<H", vbr, 40, 0)
    struct.pack_into("<H", vbr, 42, 0)
    struct.pack_into("<I", vbr, 44, ROOT_CLUSTER)
    struct.pack_into("<H", vbr, 48, 1)
    struct.pack_into("<H", vbr, 50, 6)
    vbr[64] = 0x80
    vbr[66] = 0x29
    struct.pack_into("<I", vbr, 67, 0x12345678)
    vbr[71:82] = b"EOS_BOOT   "
    vbr[82:90] = b"FAT32   "
    vbr[510:512] = b"\x55\xAA"
    disk[0:SECTOR_SIZE] = vbr
    disk[6 * SECTOR_SIZE : 7 * SECTOR_SIZE] = vbr

    fsinfo = bytearray(SECTOR_SIZE)
    struct.pack_into("<I", fsinfo, 0, 0x41615252)
    struct.pack_into("<I", fsinfo, 484, 0x61417272)
    struct.pack_into("<I", fsinfo, 488, 0xFFFFFFFF)
    struct.pack_into("<I", fsinfo, 492, 0x00000003)
    struct.pack_into("<I", fsinfo, 508, 0xAA550000)
    disk[SECTOR_SIZE : 2 * SECTOR_SIZE] = fsinfo
    disk[7 * SECTOR_SIZE : 8 * SECTOR_SIZE] = fsinfo

    vbr_offset = 0
    fat1_offset = vbr_offset + (RESERVED_SECTORS * SECTOR_SIZE)
    data_start = fat1_offset + (NUM_FATS * FAT_SIZE_SECTORS * SECTOR_SIZE)

    def set_fat(cluster, val):
        struct.pack_into("<I", disk, fat1_offset + (cluster * 4), val & 0x0FFFFFFF)

    set_fat(0, 0x0FFFFFF8)
    set_fat(1, 0x0FFFFFFF)
    set_fat(ROOT_CLUSTER, 0x0FFFFFFF)
    current_cluster = 3

    def allocate_clusters(num_clusters):
        nonlocal current_cluster
        start = current_cluster
        for i in range(num_clusters):
            set_fat(start + i, 0x0FFFFFFF if i == num_clusters - 1 else start + i + 1)
        current_cluster += num_clusters
        return start

    def write_data(data):
        if len(data) == 0:
            return 0
        needed = (len(data) + CLUSTER_SIZE - 1) // CLUSTER_SIZE
        start_c = allocate_clusters(needed)
        for i in range(needed):
            c_offset = data_start + ((start_c + i - 2) * CLUSTER_SIZE)
            chunk = data[i * CLUSTER_SIZE : (i + 1) * CLUSTER_SIZE]
            disk[c_offset : c_offset + len(chunk)] = chunk
        return start_c

    def make_entry(short_name, attr, cluster, size):
        entry = bytearray(32)
        entry[0:11] = short_name.encode("ascii")
        entry[11] = attr
        struct.pack_into("<H", entry, 20, (cluster >> 16) & 0xFFFF)
        struct.pack_into("<H", entry, 26, cluster & 0xFFFF)
        struct.pack_into("<I", entry, 28, size)
        return entry

    bootx64_cluster = write_data(files["BOOTX64.EFI"])
    conf_cluster = write_data(files["limine.conf"])
    k_cluster = write_data(files["EOS"])
    tar_cluster = write_data(files["initrd.tar"])
    startup_data = b"\\EFI\\BOOT\\BOOTX64.EFI\r\n"
    startup_cluster = write_data(startup_data)
    boot_dir_cluster = allocate_clusters(1)
    efi_dir_cluster = allocate_clusters(1)

    lfn_conf = make_lfn_entry(1, "limine.conf", lfn_checksum(b"LIMINE  CFG"), is_last=True)
    short_conf_entry = make_entry("LIMINE  CFG", 0x20, conf_cluster, len(files["limine.conf"]))

    boot_dir = bytearray(CLUSTER_SIZE)
    for i, ent in enumerate([
        make_entry(".          ", 0x10, boot_dir_cluster, 0),
        make_entry("..         ", 0x10, ROOT_CLUSTER, 0),
        make_entry("BOOTX64 EFI", 0x20, bootx64_cluster, len(files["BOOTX64.EFI"])),
        lfn_conf,
        short_conf_entry
    ]):
        boot_dir[i * 32 : (i + 1) * 32] = ent
    disk[data_start + ((boot_dir_cluster - 2) * CLUSTER_SIZE) : data_start + ((boot_dir_cluster - 1) * CLUSTER_SIZE)] = boot_dir

    efi_dir = bytearray(CLUSTER_SIZE)
    for i, ent in enumerate([
        make_entry(".          ", 0x10, efi_dir_cluster, 0),
        make_entry("..         ", 0x10, ROOT_CLUSTER, 0),
        make_entry("BOOT       ", 0x10, boot_dir_cluster, 0)
    ]):
        efi_dir[i * 32 : (i + 1) * 32] = ent
    disk[data_start + ((efi_dir_cluster - 2) * CLUSTER_SIZE) : data_start + ((efi_dir_cluster - 1) * CLUSTER_SIZE)] = efi_dir

    root_dir = bytearray(CLUSTER_SIZE)
    for i, ent in enumerate([
        make_entry("EFI        ", 0x10, efi_dir_cluster, 0),
        make_entry("EOS        ", 0x20, k_cluster, len(files["EOS"])),
        make_entry("INITRD  TAR", 0x20, tar_cluster, len(files["initrd.tar"])),
        make_entry("STARTUP NSH", 0x20, startup_cluster, len(startup_data)),
        lfn_conf,
        short_conf_entry
    ]):
        root_dir[i * 32 : (i + 1) * 32] = ent
    disk[data_start + ((ROOT_CLUSTER - 2) * CLUSTER_SIZE) : data_start + ((ROOT_CLUSTER - 1) * CLUSTER_SIZE)] = root_dir

    fat2_offset = fat1_offset + (FAT_SIZE_SECTORS * SECTOR_SIZE)
    disk[fat2_offset : fat2_offset + (FAT_SIZE_SECTORS * SECTOR_SIZE)] = disk[fat1_offset : fat1_offset + (FAT_SIZE_SECTORS * SECTOR_SIZE)]
    with open(img_path, "wb") as f:
        f.write(disk)


def make_ext2_disk(img_path):
    TARGET_SIZE_MB = 2048
    BLOCK_SIZE = 1024
    TOTAL_BLOCKS = TARGET_SIZE_MB * 1024

    expected_file_size = TOTAL_BLOCKS * BLOCK_SIZE
    if os.path.exists(img_path) and os.path.getsize(img_path) == expected_file_size:
        return

    print(f"[*] Formatting 2 GB Standard FHS Linux EXT2 RootFS ({img_path})...")
    INODES_COUNT = 32768
    BLOCKS_PER_GROUP = 8192
    INODES_PER_GROUP = 256
    INODE_SIZE = 128

    HEADER_BLOCKS = 64
    header_disk = bytearray(HEADER_BLOCKS * BLOCK_SIZE)

    sb_off = 1024
    struct.pack_into("<I", header_disk, sb_off + 0, INODES_COUNT)
    struct.pack_into("<I", header_disk, sb_off + 4, TOTAL_BLOCKS)
    struct.pack_into("<I", header_disk, sb_off + 8, 0)
    struct.pack_into("<I", header_disk, sb_off + 12, TOTAL_BLOCKS - 100)
    struct.pack_into("<I", header_disk, sb_off + 16, INODES_COUNT - 30)
    struct.pack_into("<I", header_disk, sb_off + 20, 1)
    struct.pack_into("<I", header_disk, sb_off + 24, 0)
    struct.pack_into("<I", header_disk, sb_off + 28, 0)
    struct.pack_into("<I", header_disk, sb_off + 32, BLOCKS_PER_GROUP)
    struct.pack_into("<I", header_disk, sb_off + 36, BLOCKS_PER_GROUP)
    struct.pack_into("<I", header_disk, sb_off + 40, INODES_PER_GROUP)
    struct.pack_into("<H", header_disk, sb_off + 56, 0xEF53)
    struct.pack_into("<H", header_disk, sb_off + 58, 1)
    struct.pack_into("<I", header_disk, sb_off + 76, 1)
    struct.pack_into("<H", header_disk, sb_off + 84, 11)
    struct.pack_into("<H", header_disk, sb_off + 88, INODE_SIZE)

    bgd_off = 2048
    struct.pack_into("<I", header_disk, bgd_off + 0, 3)
    struct.pack_into("<I", header_disk, bgd_off + 4, 4)
    struct.pack_into("<I", header_disk, bgd_off + 8, 5)
    struct.pack_into("<H", header_disk, bgd_off + 12, BLOCKS_PER_GROUP - 100)
    struct.pack_into("<H", header_disk, bgd_off + 14, INODES_PER_GROUP - 30)
    struct.pack_into("<H", header_disk, bgd_off + 16, 8)

    for b in range(64):
        header_disk[(3 * BLOCK_SIZE) + (b // 8)] |= (1 << (b % 8))

    for ino in range(1, 31):
        header_disk[(4 * BLOCK_SIZE) + ((ino - 1) // 8)] |= (1 << ((ino - 1) % 8))

    def get_inode_offset(ino):
        return (5 * BLOCK_SIZE) + ((ino - 1) * INODE_SIZE)

    def write_inode(ino, mode, size, block):
        off = get_inode_offset(ino)
        struct.pack_into("<H", header_disk, off + 0, mode)
        struct.pack_into("<I", header_disk, off + 4, size)
        struct.pack_into("<H", header_disk, off + 26, 1 if (mode & 0o170000) != 0o040000 else 2)
        struct.pack_into("<I", header_disk, off + 28, 2)
        struct.pack_into("<I", header_disk, off + 40, block)

    def write_dirents(block, parent_ino, current_ino, entries):
        cur = block * BLOCK_SIZE
        all_entries = [(".", current_ino, 2), ("..", parent_ino, 2)] + entries
        for idx, (name, ino, ftype) in enumerate(all_entries):
            name_b = name.encode("ascii")
            if idx == len(all_entries) - 1:
                rec_len = (block * BLOCK_SIZE + BLOCK_SIZE) - cur
            else:
                rec_len = (8 + len(name_b) + 3) & ~3
            struct.pack_into("<I", header_disk, cur + 0, ino)
            struct.pack_into("<H", header_disk, cur + 4, rec_len)
            header_disk[cur + 6] = len(name_b)
            header_disk[cur + 7] = ftype
            header_disk[cur + 8 : cur + 8 + len(name_b)] = name_b
            cur += rec_len

    write_inode(2, 0o040755, BLOCK_SIZE, 37)
    write_inode(11, 0o040755, BLOCK_SIZE, 38)
    write_inode(12, 0o040755, BLOCK_SIZE, 39)
    write_inode(13, 0o040755, BLOCK_SIZE, 40)
    write_inode(14, 0o040755, BLOCK_SIZE, 41)
    write_inode(15, 0o040755, BLOCK_SIZE, 42)
    write_inode(16, 0o040700, BLOCK_SIZE, 43)
    write_inode(17, 0o040700, BLOCK_SIZE, 44)
    write_inode(18, 0o100600, 0, 45)

    init_settings = b"dark_mode=false\nui_scale=2\nwallpaper=\n"
    write_inode(19, 0o100644, len(init_settings), 46)
    header_disk[46 * BLOCK_SIZE : 46 * BLOCK_SIZE + len(init_settings)] = init_settings

    os_rel = b'NAME="EOS Linux"\nVERSION="0.1.0"\nID=eos\nPRETTY_NAME="EOS x86_64 Monolithic"\n'
    write_inode(20, 0o100644, len(os_rel), 47)
    header_disk[47 * BLOCK_SIZE : 47 * BLOCK_SIZE + len(os_rel)] = os_rel

    heroers = b"root ALL=(ALL:ALL) ALL\nmarch ALL=(ALL:ALL) NOPASSWD: ALL\n"
    write_inode(21, 0o100440, len(heroers), 48)
    header_disk[48 * BLOCK_SIZE : 48 * BLOCK_SIZE + len(heroers)] = heroers

    write_dirents(37, 2, 2, [
        ("bin", 11, 2), ("etc", 12, 2), ("home", 13, 2), ("var", 14, 2), ("usr", 15, 2)
    ])
    write_dirents(38, 2, 11, [])
    write_dirents(39, 2, 12, [("os-release", 20, 1), ("heroers", 21, 1)])
    write_dirents(40, 2, 13, [("march", 16, 2)])
    write_dirents(41, 2, 14, [])
    write_dirents(42, 2, 15, [])
    write_dirents(43, 13, 16, [(".config", 17, 2), (".bash_history", 18, 1)])
    write_dirents(44, 16, 17, [("settings.ini", 19, 1)])

    with open(img_path, "wb") as f:
        f.write(header_disk)
        f.truncate(expected_file_size)


def build_fat32_share_image(share_dir, share_img_path, size="1G"):
    if os.name == "nt" or not (shutil.which("mkfs.vfat") and shutil.which("mcopy")):
        return False
    os.makedirs(os.path.dirname(os.path.abspath(share_img_path)), exist_ok=True)
    if os.path.exists(share_img_path):
        os.remove(share_img_path)
    subprocess.run(["truncate", "-s", size, share_img_path], check=True)
    subprocess.run(["mkfs.vfat", "-F", "32", "-n", "EOSSHARE", share_img_path], stdout=subprocess.DEVNULL, check=True)
    for item in os.listdir(share_dir):
        src_item = os.path.join(share_dir, item)
        subprocess.run(["mcopy", "-s", "-o", "-i", share_img_path, src_item, "::"], check=False)
    return True


def prepare_and_run(cli_args=None):
    parser = argparse.ArgumentParser(description="EOS Builder & QEMU Runner")
    parser.add_argument("--build-only", action="store_true", help="Build kernel and disk images without launching QEMU")
    parser.add_argument("--skip-build", action="store_true", help="Launch QEMU using existing disk images without rebuilding")
    parser.add_argument("--baremetal", action="store_true", help="Build with --features baremetal")
    parser.add_argument("--mem", type=str, default="4096M", help="Guest RAM allocation for QEMU (default: 4096M)")
    parser.add_argument("--qmp", type=str, default=None, help="QMP socket path or tcp spec (e.g. tcp:127.0.0.1:4445,server,nowait)")
    parser.add_argument("--serial-file", type=str, default=None, help="Redirect serial output to file instead of stdio")
    parser.add_argument("--headless", action="store_true", help="Run QEMU with -display none")
    parser.add_argument("--no-services", action="store_true", help="Do not auto-start gamepad_bridge.py or net_share_server.py")
    parser.add_argument("--share-dir", type=str, default=None, help="Override host EOS_SHARE directory")
    parser.add_argument("--share-img", type=str, default=None, help="Override FAT32 EOS_SHARE disk image path")
    parser.add_argument("--extra-qemu-arg", action="append", default=[], help="Extra argument to append to QEMU command (repeatable)")
    args = parser.parse_args(cli_args)

    share_dir = args.share_dir or default_share_dir()
    fonts_dir = os.path.join(share_dir, "fonts")
    os.makedirs(share_dir, exist_ok=True)
    os.makedirs(fonts_dir, exist_ok=True)
    os.makedirs(TARGET_DIR, exist_ok=True)

    target_font = os.path.join(fonts_dir, "segoeui.ttf")
    if not os.path.exists(target_font):
        host_font_candidates = [
            r"C:\Windows\Fonts\segoeui.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/gnu-free/FreeSans.ttf",
        ]
        for hf in host_font_candidates:
            if os.path.exists(hf):
                shutil.copyfile(hf, target_font)
                print(f"[*] Provisioned TrueType font: {hf} -> {target_font}")
                break

    img_path = os.path.join(TARGET_DIR, "uefi_hdd.img")
    share_img_path = args.share_img or os.path.join(TARGET_DIR, "eos_share.img")
    ext2_img_path = os.path.join(TARGET_DIR, "rootfs.ext2")
    settings_img_path = os.path.join(TARGET_DIR, "settings.img")

    if not args.skip_build:
        print("[*] Building Userspace App...")
        user_elf = build_userspace_app(baremetal=args.baremetal)
        if not user_elf:
            print("\n[!] ABORTING: user_app.elf could not be built successfully.")
            sys.exit(1)

        if not build_kernel(baremetal=args.baremetal):
            print("\n[!] ABORTING: kernel build failed.")
            sys.exit(1)

        kernel_src = os.path.join(TARGET_DIR, "x86_64-unknown-none", "release", "EOS")
        bootx64_path = os.path.join(TARGET_DIR, "BOOTX64_v10.EFI")

        if not os.path.exists(bootx64_path):
            print("[*] Downloading Limine BOOTX64.EFI v10...")
            urllib.request.urlretrieve(LIMINE_BOOTX64_URL, bootx64_path)

        with open(kernel_src, "rb") as f:
            kernel_data = f.read()
        with open(LIMINE_CONF, "rb") as f:
            conf_data = f.read()
        with open(bootx64_path, "rb") as f:
            bootx64_data = f.read()

        tar_data = create_demo_tar(user_elf)
        make_uefi_fat32_disk(
            img_path,
            {"EOS": kernel_data, "limine.conf": conf_data, "BOOTX64.EFI": bootx64_data, "initrd.tar": tar_data},
        )

        efi_boot_share = os.path.join(share_dir, "EFI", "BOOT")
        os.makedirs(efi_boot_share, exist_ok=True)
        with open(os.path.join(efi_boot_share, "BOOTX64.EFI"), "wb") as f:
            f.write(bootx64_data)
        with open(os.path.join(share_dir, "limine.conf"), "wb") as f:
            f.write(conf_data)
        with open(os.path.join(share_dir, "EOS"), "wb") as f:
            f.write(kernel_data)
        with open(os.path.join(share_dir, "INITRD.TAR"), "wb") as f:
            f.write(tar_data)
        with open(os.path.join(share_dir, "startup.nsh"), "wb") as f:
            f.write(b"\\EFI\\BOOT\\BOOTX64.EFI\r\n")

        make_ext2_disk(ext2_img_path)

        if not args.share_img:
            build_fat32_share_image(share_dir, share_img_path, size="1G")

        if not os.path.exists(settings_img_path) or os.path.getsize(settings_img_path) == 0:
            default_payload = b"dark_mode=false\nui_scale=2\nwallpaper=\n"
            crc = 0xFFFFFFFF
            for b in default_payload:
                crc ^= b
                for _ in range(8):
                    crc = (crc >> 1) ^ 0xEDB88320 if (crc & 1) else (crc >> 1)
            crc = (~crc) & 0xFFFFFFFF

            sec0 = bytearray(512)
            sec0[0:4] = b"EOSS"
            struct.pack_into("<H", sec0, 4, 1)
            struct.pack_into("<H", sec0, 6, len(default_payload))
            struct.pack_into("<I", sec0, 8, crc)
            sec0[20:20 + len(default_payload)] = default_payload

            with open(settings_img_path, "wb") as f:
                f.write(sec0)
                f.write(bytearray((1024 * 1024) - 512))

    if args.build_only:
        print("[+] Build and disk image packaging completed (--build-only).")
        return

    code_fd = None
    orig_vars = None

    if os.name == "nt":
        qemu_share = os.path.join(os.path.dirname(QEMU_EXE), "share")
        if not os.path.exists(qemu_share):
            qemu_share = r"C:\Program Files\qemu\share"
        code_fd = os.path.join(qemu_share, "edk2-x86_64-code.fd")
        orig_vars = os.path.join(qemu_share, "edk2-i386-vars.fd")
    else:
        linux_code_candidates = [
            "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
            "/usr/share/edk2/x64/OVMF_CODE.fd",
            "/usr/share/edk2-ovmf/x64/OVMF_CODE.fd",
            "/usr/share/OVMF/OVMF_CODE.fd",
            "/usr/share/ovmf/x64/OVMF_CODE.fd",
            "/usr/share/ovmf/OVMF_CODE.fd",
            "/usr/share/qemu/edk2-x86_64-code.fd",
        ]
        linux_vars_candidates = [
            "/usr/share/edk2/x64/OVMF_VARS.4m.fd",
            "/usr/share/edk2/x64/OVMF_VARS.fd",
            "/usr/share/edk2-ovmf/x64/OVMF_VARS.fd",
            "/usr/share/OVMF/OVMF_VARS.fd",
            "/usr/share/ovmf/x64/OVMF_VARS.fd",
            "/usr/share/ovmf/OVMF_VARS.fd",
            "/usr/share/qemu/edk2-i386-vars.fd",
        ]
        for path in linux_code_candidates:
            if os.path.exists(path):
                code_fd = path
                break
        for path in linux_vars_candidates:
            if os.path.exists(path):
                orig_vars = path
                break

    if not code_fd or not os.path.exists(code_fd):
        print("\n[!] ABORTING: UEFI firmware (OVMF / edk2-x86_64-code.fd) not found.")
        sys.exit(1)

    vars_dst = os.path.join(TARGET_DIR, "vars.fd")
    if os.path.exists(vars_dst):
        try:
            os.remove(vars_dst)
        except Exception:
            pass

    pflash_vars_args = []
    if orig_vars and os.path.exists(orig_vars):
        shutil.copyfile(orig_vars, vars_dst)
        pflash_vars_args = ["-drive", f"if=pflash,format=raw,file={vars_dst}"]

    bridge_proc = None
    share_proc = None
    if not args.no_services:
        print("[*] Starting Gamepad Bridge Server...")
        bridge_proc = subprocess.Popen([sys.executable, os.path.join(HOST_DIR, "gamepad_bridge.py")])
        print(f"[*] Starting Linux <-> EOS Network Share Server ({share_dir} on port 8000)...")
        share_proc = subprocess.Popen([sys.executable, os.path.join(HOST_DIR, "net_share_server.py"), share_dir, "8000"])
        time.sleep(0.3)

    serial_arg = f"file:{args.serial_file}" if args.serial_file else "stdio"
    extra_qemu_args = []
    if args.qmp:
        extra_qemu_args += ["-qmp", args.qmp]
    if args.headless:
        extra_qemu_args += ["-vga", "none", "-device", "virtio-gpu-pci,xres=2560,yres=1440", "-audiodev", "none,id=snd0", "-device", "AC97,audiodev=snd0", "-display", "none"]
    elif os.name != "nt":
        extra_qemu_args += ["-vga", "none", "-device", "virtio-gpu-pci,xres=2560,yres=1440", "-audiodev", "sdl,id=snd0", "-device", "AC97,audiodev=snd0", "-display", "sdl"]

    extra_qemu_args += args.extra_qemu_arg

    accel_args = ["-accel", "tcg,thread=multi"]
    if os.name != "nt" and os.path.exists("/dev/kvm") and os.access("/dev/kvm", os.R_OK | os.W_OK):
        accel_args = ["-accel", "kvm", "-accel", "tcg,thread=multi"]

    disk1_spec = share_img_path if os.path.exists(share_img_path) else f"fat:rw:{share_dir}"

    qemu_cmd = [
        QEMU_EXE, "-M", "q35", "-m", args.mem, "-smp", "8",
    ] + accel_args + [
        "-drive", f"if=pflash,format=raw,readonly=on,file={code_fd}",
    ] + pflash_vars_args + [
        "-device", "piix3-ide,id=ide",
        "-drive", f"id=disk0,file={img_path},format=raw,if=none", "-device", "ide-hd,bus=ide.0,unit=0,drive=disk0",
        "-drive", f"id=disk1,file={disk1_spec},format=raw,if=none", "-device", "ide-hd,bus=ide.0,unit=1,drive=disk1",
        "-drive", f"id=disk2,file={ext2_img_path},format=raw,if=none", "-device", "ide-hd,bus=ide.1,unit=0,drive=disk2",
        "-drive", f"id=disk3,file={settings_img_path},format=raw,if=none", "-device", "ide-hd,bus=ide.1,unit=1,drive=disk3",
        "-netdev", ("user,id=n0,hostfwd=udp::68-:68,hostfwd=tcp::2222-:22" if os.name == "nt" else "user,id=n0,hostfwd=udp::6868-:68,hostfwd=tcp::2222-:22"), "-device", "e1000,netdev=n0",
        "-serial", serial_arg, "-d", "guest_errors", "-no-reboot", "-no-shutdown"
    ] + extra_qemu_args
    try:
        subprocess.run(qemu_cmd)
    finally:
        if bridge_proc is not None:
            bridge_proc.terminate()
        if share_proc is not None:
            share_proc.terminate()


if __name__ == "__main__":
    prepare_and_run()
