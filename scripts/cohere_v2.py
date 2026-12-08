#!/usr/bin/env python3
"""Provision the isolated Cohere Transcribe 2 shared library (Vulkan + AVX2 CPU).
Cargo only links the finished SDK."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import stat
import subprocess
import sys
import time

SCRIPTS = Path(__file__).resolve().parent
WINDOWS = sys.platform == 'win32'
BUILD_TREES = (
    'crispasr-src',
    'ggml-src',
    'vulkan-headers-src',
    'vulkan-hpp-src',
    'spirv-headers-src',
    'spirv-headers-build',
    'build',
    'deps',
)


def run(args):
    subprocess.run([str(arg) for arg in args], check=True, stdout=sys.stderr)


def build(args):
    if not WINDOWS:
        args = ['nice', '-n', '10'] + args
        if os.environ.get('KINEWRIGHT_COHERE_V2_OFFLINE_BUILD') == '1':
            args = ['unshare', '-rn'] + args
    started = time.monotonic()
    run(args)
    print(f'Cohere-v2 build step: {time.monotonic() - started:.2f}s', file=sys.stderr)


def cpu_only_requested():
    return os.environ.get('KINEWRIGHT_COHERE_V2_CPU_ONLY') == '1'


def find_windows_vulkan_sdk():
    env_sdk = os.environ.get('VULKAN_SDK')
    if env_sdk and Path(env_sdk).is_dir():
        return Path(env_sdk)
    base = Path('C:/VulkanSDK')
    if base.is_dir():
        candidates = sorted((p for p in base.iterdir() if p.is_dir()), reverse=True)
        for candidate in candidates:
            if (candidate / 'Bin' / 'glslc.exe').is_file():
                return candidate
    return None


def find_glslc():
    if WINDOWS:
        sdk = find_windows_vulkan_sdk()
        if sdk and (sdk / 'Bin' / 'glslc.exe').is_file():
            return sdk / 'Bin' / 'glslc.exe'
    found = shutil.which('glslc')
    return Path(found) if found else None


def find_linux_vulkan_lib():
    for candidate in (
        '/usr/lib/libvulkan.so',
        '/usr/lib/x86_64-linux-gnu/libvulkan.so',
        '/usr/lib64/libvulkan.so',
        '/usr/lib/libvulkan.so.1',
        '/usr/lib/x86_64-linux-gnu/libvulkan.so.1',
    ):
        path = Path(candidate)
        if path.exists():
            return path
    return None


def build_key():
    tools = []
    for name in ('cmake', 'ninja'):
        executable = shutil.which(name)
        if executable is None:
            raise RuntimeError(f'Cohere-v2 requires {name} on PATH')
        tools.append(Path(executable))
    vulkan = not cpu_only_requested()
    if vulkan:
        glslc = find_glslc()
        if glslc is None:
            raise RuntimeError(
                'Cohere-v2 Vulkan build requires glslc (install glslc/shaderc on Linux, '
                'or the LunarG Vulkan SDK on Windows; or set KINEWRIGHT_COHERE_V2_CPU_ONLY=1)'
            )
        tools.append(glslc)
    compiler = os.environ.get('CXX', 'cl' if WINDOWS else 'c++')
    result = subprocess.run([compiler] + ([] if WINDOWS else ['--version']),
                            capture_output=True, check=False)
    digest = hashlib.sha256()
    digest.update(platform.system().encode())
    digest.update(platform.machine().encode())
    digest.update(b'vulkan=1' if vulkan else b'vulkan=0')
    digest.update(result.stdout + result.stderr)
    for name in ('CC', 'CXX', 'CFLAGS', 'CXXFLAGS', 'LDFLAGS'):
        digest.update(name.encode() + b'=' + os.environ.get(name, '').encode())
    for executable in tools:
        digest.update(executable.read_bytes())
    inputs = [
        SCRIPTS / 'cohere-v2-pins.json',
        SCRIPTS / 'cohere_v2.py',
        SCRIPTS / 'setup-cohere-v2.sh',
        SCRIPTS / 'setup-cohere-v2.ps1',
        *SCRIPTS.glob('cohere-v2-wrapper/*'),
        *SCRIPTS.glob('cohere-v2-patches/*.patch'),
        *SCRIPTS.glob('cohere-v2-ggml-patches/*.patch'),
    ]
    for path in sorted(p for p in inputs if p.is_file()):
        digest.update(path.relative_to(SCRIPTS).as_posix().encode() + b'\0' + path.read_bytes())
    return digest.hexdigest()


@contextlib.contextmanager
def cache_lock(path):
    with path.open('a+b') as handle:
        if WINDOWS:
            import msvcrt
            if handle.tell() == 0:
                handle.write(b'\0')
                handle.flush()
            handle.seek(0)
            import ctypes
            import ctypes.wintypes

            class Overlapped(ctypes.Structure):
                _fields_ = [
                    ('Internal', ctypes.c_size_t),
                    ('InternalHigh', ctypes.c_size_t),
                    ('Offset', ctypes.wintypes.DWORD),
                    ('OffsetHigh', ctypes.wintypes.DWORD),
                    ('hEvent', ctypes.wintypes.HANDLE),
                ]

            overlap = Overlapped()
            lock = ctypes.windll.kernel32.LockFileEx
            lock.argtypes = [
                ctypes.wintypes.HANDLE,
                ctypes.wintypes.DWORD,
                ctypes.wintypes.DWORD,
                ctypes.wintypes.DWORD,
                ctypes.wintypes.DWORD,
                ctypes.POINTER(Overlapped),
            ]
            if not lock(msvcrt.get_osfhandle(handle.fileno()), 2, 0, 1, 0, ctypes.byref(overlap)):
                raise OSError('Could not lock Cohere-v2 cache')
        else:
            import fcntl
            fcntl.flock(handle, fcntl.LOCK_EX)
        yield


def retry_readonly(function, path, exc_info):
    error = exc_info[1]
    if not isinstance(error, PermissionError):
        raise error
    os.chmod(path, os.stat(path).st_mode | stat.S_IWRITE)
    function(path)


def remove_tree(path):
    shutil.rmtree(path, onerror=retry_readonly)


def fetch(path, pin):
    if path.exists():
        remove_tree(path)
    path.mkdir(parents=True)
    run(['git', 'init', '--quiet', path])
    run(['git', '-C', path, 'config', 'core.longpaths', 'true'])
    run(['git', '-C', path, 'remote', 'add', 'origin', pin['url']])
    run(['git', '-C', path, 'fetch', '--depth=1', 'origin', pin['commit']])
    run(['git', '-C', path, 'checkout', '--quiet', '--detach', 'FETCH_HEAD'])
    actual = subprocess.check_output(['git', '-C', str(path), 'rev-parse', 'HEAD'], text=True).strip()
    if actual != pin['commit']:
        raise RuntimeError(f'Source pin mismatch: {path}: {actual}')
    run(['git', '-C', path, 'diff-files', '--quiet', '--'])


def discard_build_trees(root):
    for directory in BUILD_TREES:
        if (root / directory).exists():
            try:
                remove_tree(root / directory)
            except OSError as error:
                print(f'Warning: could not remove Cohere-v2 build tree {root / directory}: {error}', file=sys.stderr)


def preserve_notices(root):
    notices = root / 'share' / 'licenses' / 'cohere-v2'
    notices.mkdir(parents=True, exist_ok=True)
    shutil.copy2(root / 'crispasr-src' / 'LICENSE', notices / 'CrispASR-MIT.txt')
    shutil.copy2(root / 'ggml-src' / 'LICENSE', notices / 'ggml-MIT.txt')


def sdk_complete(root, key):
    complete = root / '.build-key'
    libraries = (
        ('lib/cohere_v2_c.lib', 'bin/cohere_v2_c.dll')
        if WINDOWS
        else ('lib/libcohere_v2_c.so',)
    )
    required = (
        *libraries,
        'include/kinewright_cohere_v2/kinewright_cohere_v2_c.h',
        'share/licenses/cohere-v2/CrispASR-MIT.txt',
        'share/licenses/cohere-v2/ggml-MIT.txt',
    )
    return (
        complete.is_file()
        and complete.read_text().strip() == key
        and all((root / path).is_file() for path in required)
    )


def prepare_vulkan_deps(root, pins):
    deps = root / 'deps' / 'vulkan'
    include_dir = deps / 'include'
    include_dir.mkdir(parents=True, exist_ok=True)

    vk_headers = root / 'vulkan-headers-src'
    vk_hpp = root / 'vulkan-hpp-src'
    spirv_headers = root / 'spirv-headers-src'
    fetch(vk_headers, pins['vulkan_headers'])
    fetch(vk_hpp, pins['vulkan_hpp'])
    fetch(spirv_headers, pins['spirv_headers'])

    shutil.copytree(vk_headers / 'include', include_dir, dirs_exist_ok=True)
    shutil.copytree(vk_hpp / 'vulkan', include_dir / 'vulkan', dirs_exist_ok=True)

    build([
        'cmake',
        '-S', spirv_headers,
        '-B', root / 'spirv-headers-build',
        '-G', 'Ninja',
        '-DCMAKE_BUILD_TYPE=Release',
        '-DSPIRV_HEADERS_ENABLE_TESTS=OFF',
        '-DSPIRV_HEADERS_ENABLE_INSTALL=ON',
        f'-DCMAKE_INSTALL_PREFIX={deps}',
    ])
    build(['cmake', '--install', root / 'spirv-headers-build'])
    return deps


def provision(root, key):
    complete = root / '.build-key'
    if sdk_complete(root, key):
        discard_build_trees(root)
        return
    complete.unlink(missing_ok=True)
    pins = json.loads((SCRIPTS / 'cohere-v2-pins.json').read_text())
    crispasr = root / 'crispasr-src'
    ggml = root / 'ggml-src'
    fetch(crispasr, pins['crispasr'])
    fetch(ggml, pins['ggml'])

    for patch in sorted(SCRIPTS.glob('cohere-v2-patches/*.patch')):
        run(['git', '-C', crispasr, 'apply', '--check', patch])
        run(['git', '-C', crispasr, 'apply', patch])
    for patch in sorted(SCRIPTS.glob('cohere-v2-ggml-patches/*.patch')):
        run(['git', '-C', ggml, 'apply', '--check', patch])
        run(['git', '-C', ggml, 'apply', patch])

    for directory in ('build', 'lib', 'bin', 'deps', 'spirv-headers-build'):
        shutil.rmtree(root / directory, ignore_errors=True)

    vulkan = not cpu_only_requested()
    cmake_args = [
        'cmake',
        '-S', SCRIPTS / 'cohere-v2-wrapper',
        '-B', root / 'build',
        '-G', 'Ninja',
        '-DCMAKE_BUILD_TYPE=Release',
        '-DCMAKE_INSTALL_LIBDIR=lib',
        f'-DCMAKE_INSTALL_PREFIX={root}',
        f'-DCRISPASR_SRC_DIR={crispasr}',
        f'-DGGML_SRC_DIR={ggml}',
        f'-DGGML_VULKAN={"ON" if vulkan else "OFF"}',
    ]
    if vulkan:
        glslc = find_glslc()
        if glslc is None:
            raise RuntimeError('Cohere-v2 Vulkan build requires glslc on PATH or in VULKAN_SDK')
        vulkan_deps = prepare_vulkan_deps(root, pins)
        cmake_args.append(f'-DVulkan_GLSLC_EXECUTABLE={glslc}')
        cmake_args.append(f'-DVulkan_INCLUDE_DIR={vulkan_deps / "include"}')
        cmake_args.append(f'-DCMAKE_PREFIX_PATH={vulkan_deps}')
        if WINDOWS:
            sdk = find_windows_vulkan_sdk()
            if sdk is None or not (sdk / 'Lib' / 'vulkan-1.lib').is_file():
                raise RuntimeError('Windows Vulkan build requires VULKAN_SDK with Lib/vulkan-1.lib')
            cmake_args.append(f'-DVulkan_LIBRARY={sdk / "Lib" / "vulkan-1.lib"}')
        else:
            vk_lib = find_linux_vulkan_lib()
            if vk_lib is None:
                raise RuntimeError('Linux Vulkan build requires libvulkan.so (libvulkan-dev / vulkan-icd-loader)')
            cmake_args.append(f'-DVulkan_LIBRARY={vk_lib}')
    else:
        pass

    if not WINDOWS:
        cmake_args.append(f'-DCMAKE_INSTALL_RPATH={root / "lib"}')

    build(cmake_args)
    build(['cmake', '--build', root / 'build', '--parallel', '4'])
    build(['cmake', '--install', root / 'build'])
    preserve_notices(root)

    partial = root / '.build-key.part'
    partial.write_text(key + '\n')
    partial.replace(complete)
    if not sdk_complete(root, key):
        complete.unlink()
        raise RuntimeError(f'Cohere-v2 shared library installation incomplete: {root}')
    discard_build_trees(root)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--print-key', action='store_true')
    args = parser.parse_args()
    if platform.machine().lower() not in ('x86_64', 'amd64'):
        raise RuntimeError('Cohere-v2 requires an x86-64 AVX2 machine')
    key = build_key()
    if args.print_key:
        print(key)
        return
    cache = os.environ.get('KINEWRIGHT_COHERE_V2_CACHE')
    if not cache:
        base = (
            Path(os.environ.get('LOCALAPPDATA', Path.home() / 'AppData/Local'))
            if WINDOWS
            else Path(os.environ.get('XDG_CACHE_HOME', Path.home() / '.cache'))
        )
        cache = base / 'kinewright' / 'cohere-v2'
    cache = Path(cache).resolve()
    cache.mkdir(parents=True, exist_ok=True)
    root = cache / key
    with cache_lock(cache / (key + '.lock')):
        root.mkdir(exist_ok=True)
        provision(root, key)
    print(root)


if __name__ == '__main__':
    try:
        main()
    except (RuntimeError, FileNotFoundError) as error:
        sys.exit(f'Cohere-v2 provisioning: {error}')
