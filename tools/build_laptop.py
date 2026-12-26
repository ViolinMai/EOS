#!/usr/bin/env python3
"""Build a Bare-Metal Laptop Hybrid ISO image for EOS (--features baremetal)."""

import io
import os
import shutil
import subprocess
import sys
import tarfile

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KERNEL_DIR = os.path.join(REPO_ROOT, "kernel")
USERSPACE_DIR = os.path.join(REPO_ROOT, "userspace")
TARGET_DIR = os.path.join(REPO_ROOT, "target")


def main():
    print("[1/4] Building Userspace (--features baremetal)...")
    res_u = subprocess.run(
        ["cargo", "build", "--release", "--features", "baremetal", "--target", "x86_64-unknown-linux-musl"],
        cwd=USERSPACE_DIR,
    )
    if res_u.returncode != 0:
        sys.exit(1)

    print("[2/4] Building EOS Kernel with --features baremetal (QEMU untouched)...")
    res_k = subprocess.run(
        ["cargo", "build", "--release", "-Z", "build-std=core,alloc", "--features", "baremetal"],
        cwd=KERNEL_DIR,
    )
    if res_k.returncode != 0:
        sys.exit(1)

    limine_dir = os.path.join(TARGET_DIR, "limine_bin")
    if not os.path.exists(limine_dir):
        subprocess.run([
            "git", "clone", "--depth=1", "--branch=v10.x-binary",
            "https://github.com/limine-bootloader/limine.git", limine_dir
        ], check=True)
        subprocess.run(["make", "-C", limine_dir], check=True)

    iso_root = os.path.join(TARGET_DIR, "iso_laptop_root")
    if os.path.exists(iso_root):
        shutil.rmtree(iso_root)
    os.makedirs(os.path.join(iso_root, "boot", "limine"), exist_ok=True)
    os.makedirs(os.path.join(iso_root, "EFI", "BOOT"), exist_ok=True)

    kernel_src = os.path.join(TARGET_DIR, "x86_64-unknown-none", "release", "EOS")
    user_elf_src = os.path.join(USERSPACE_DIR, "target", "x86_64-unknown-linux-musl", "release", "user_app")
    if not os.path.exists(user_elf_src):
        print(f"[!] Missing compiled {user_elf_src}")
        sys.exit(1)

    initrd_out = os.path.join(iso_root, "INITRD.TAR")
    with tarfile.open(initrd_out, "w") as tar:
        def add_bytes(name, data):
            ti = tarfile.TarInfo(name=name)
            ti.size = len(data)
            tar.addfile(ti, io.BytesIO(data))

        add_bytes("readme.txt", b"EOS Live Environment (Bare-Metal)\r\n")
        with open(user_elf_src, "rb") as uf:
            add_bytes("user_app.elf", uf.read())

        font_candidates = [
            "/mnt/storage/delete/EOS_SHARE/fonts/SFPRODISPLAYREGULAR.OTF",
            os.path.join(TARGET_DIR, "EOS_SHARE", "fonts", "SFPRODISPLAYREGULAR.OTF"),
            "/mnt/storage/delete/EOS_SHARE/fonts/segoeui.ttf",
            os.path.join(TARGET_DIR, "EOS_SHARE", "fonts", "segoeui.ttf"),
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        ]
        for fc in font_candidates:
            if os.path.exists(fc):
                with open(fc, "rb") as ff:
                    fname = os.path.basename(fc)
                    add_bytes(fname, ff.read())
                print(f"[*] Embedded vector font in Live INITRD.TAR: {fname}")
                break

    shutil.copy(kernel_src, os.path.join(iso_root, "EOS"))
    shutil.copy(kernel_src, os.path.join(iso_root, "EOS.BAK"))
    shutil.copy(initrd_out, os.path.join(iso_root, "INITRD.BAK"))

    limine_cfg = """timeout: 3

/EOS Laptop (Bare-Metal Debug Log)
    protocol: limine
    path: boot():/EOS
    module_path: boot():/INITRD.TAR

/EOS Laptop (Rollback Backup)
    protocol: limine
    path: boot():/EOS.BAK
    module_path: boot():/INITRD.BAK
"""
    with open(os.path.join(iso_root, "limine.conf"), "w") as f:
        f.write(limine_cfg)
    with open(os.path.join(iso_root, "boot", "limine", "limine.conf"), "w") as f:
        f.write(limine_cfg)

    for f in ["limine-bios.sys", "limine-bios-cd.bin", "limine-uefi-cd.bin"]:
        shutil.copy(os.path.join(limine_dir, f), os.path.join(iso_root, "boot", "limine", f))
    shutil.copy(os.path.join(limine_dir, "BOOTX64.EFI"), os.path.join(iso_root, "EFI", "BOOT", "BOOTX64.EFI"))

    iso_out = os.path.join(TARGET_DIR, "EOS_Laptop.iso")
    print(f"[3/4] Packaging Laptop Hybrid ISO -> {iso_out}...")
    subprocess.run([
        "xorriso", "-as", "mkisofs",
        "-R", "-r", "-J",
        "-b", "boot/limine/limine-bios-cd.bin",
        "-no-emul-boot", "-boot-load-size", "4", "-boot-info-table",
        "-hfsplus", "-apm-block-size", "2048",
        "--efi-boot", "boot/limine/limine-uefi-cd.bin",
        "-efi-boot-part", "--efi-boot-image", "--protective-msdos-label",
        iso_root, "-o", iso_out
    ], check=True)

    print("[4/4] Installing Limine BIOS stage...")
    subprocess.run([os.path.join(limine_dir, "limine"), "bios-install", iso_out], check=True)
    print(f"\n[+] DONE! Laptop ISO ready: {iso_out}")


if __name__ == "__main__":
    main()
