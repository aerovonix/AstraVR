"""Build and package the AstraVR host APK for the tablet.

usage: python -I tools/package.py [--no-build] [--with-x86_64]

--with-x86_64 also builds an x86_64 library so the APK runs in the Android emulator.

Builds host/ with cargo-ndk (arm64), strips the library, and assembles a
NativeActivity APK with aapt2 / zipalign / apksigner from the Android SDK.
Output: out/AstraVR.apk
"""
import os, sys, subprocess, shutil, tempfile, zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SDK = (os.environ.get('ANDROID_HOME') or os.environ.get('ANDROID_SDK_ROOT')
       or os.path.expandvars(r'%LOCALAPPDATA%\Android\Sdk'))


def pick(kind, preferred):
    """The preferred SDK component version if installed, else the newest one there."""
    base = os.path.join(SDK, kind)
    if os.path.isdir(os.path.join(base, preferred)):
        return os.path.join(base, preferred)
    have = sorted(os.listdir(base), key=lambda v: [int(x) if x.isdigit() else 0 for x in v.replace('-', '.').split('.')]) if os.path.isdir(base) else []
    if not have:
        raise SystemExit(f'no {kind} in {SDK}')
    return os.path.join(base, have[-1])


BT = pick('build-tools', '36.1.0')
JAR = os.path.join(SDK, 'platforms', 'android-35', 'android.jar')
# The pinned NDK if the SDK has it (CI images preset ANDROID_NDK_HOME to another version),
# else ANDROID_NDK_HOME, else the newest in the SDK.
NDK_DIR = os.path.join(SDK, 'ndk', '29.0.14206865')
if not os.path.isdir(NDK_DIR):
    NDK_DIR = os.environ.get('ANDROID_NDK_HOME') or pick('ndk', '29.0.14206865')
TARGET = os.path.join(ROOT, 'third_party', 'ALVR', 'target')
KS = os.path.join(ROOT, 'tools', 'astravr.keystore')
KS_PASS = 'astravr'
OUT = os.path.join(ROOT, 'out')
ABIS = {'arm64-v8a': 'aarch64-linux-android'}
if '--with-x86_64' in sys.argv:
    ABIS['x86_64'] = 'x86_64-linux-android'


def short(path):
    """8.3 short path: the cc crate cannot run compilers from paths with spaces."""
    import ctypes
    buf = ctypes.create_unicode_buffer(1024)
    ctypes.windll.kernel32.GetShortPathNameW(path, buf, 1024)
    return buf.value or path


def run(*a, **kw):
    r = subprocess.run(a, capture_output=True, text=True, **kw)
    if r.returncode:
        print(r.stdout[-4000:], r.stderr[-4000:])
        raise SystemExit(f'failed: {os.path.basename(a[0])}')
    return r.stdout


MANIFEST = '''<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.astravr.host"
    android:versionCode="{vc}" android:versionName="{vn}">
    <uses-sdk android:minSdkVersion="31" android:targetSdkVersion="35" />
    <uses-permission android:name="android.permission.INTERNET" />
    <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
    <uses-permission android:name="android.permission.ACCESS_WIFI_STATE" />
    <uses-permission android:name="android.permission.CHANGE_WIFI_MULTICAST_STATE" />
    <uses-permission android:name="android.permission.WAKE_LOCK" />
    <!-- Voice typing: the speech recognizer checks it, though the audio is the headset's. -->
    <uses-permission android:name="android.permission.RECORD_AUDIO" />
    <uses-permission android:name="android.permission.FOREGROUND_SERVICE" />
    <uses-permission android:name="android.permission.FOREGROUND_SERVICE_CONNECTED_DEVICE" />
    <!-- Shizuku: starting the window helper without a computer. -->
    <uses-permission android:name="moe.shizuku.manager.permission.API_V23" />
    <!-- Package visibility (Android 11+): launchable apps and Cardboard/Daydream apps. -->
    <queries>
        <package android:name="moe.shizuku.privileged.api" />
        <intent><action android:name="android.intent.action.MAIN" /><category android:name="android.intent.category.LAUNCHER" /></intent>
        <intent><action android:name="android.intent.action.MAIN" /><category android:name="com.google.intent.category.CARDBOARD" /></intent>
        <intent><action android:name="android.intent.action.MAIN" /><category android:name="com.google.intent.category.DAYDREAM" /></intent>
        <!-- OpenXR apps, including ones with no launcher entry (DroidDeck's SteamVR view). -->
        <intent><action android:name="android.intent.action.MAIN" /><category android:name="org.khronos.openxr.intent.category.IMMERSIVE_HMD" /></intent>
        <intent><action android:name="com.droiddeck.launcher.XR" /></intent>
        <!-- Voice typing: speech recognition services. -->
        <intent><action android:name="android.speech.RecognitionService" /></intent>
    </queries>
    <uses-feature android:glEsVersion="0x00030002" android:required="true" />
    <application android:name="dev.astravr.guest.GuestApp" android:label="@string/app_name" android:description="@string/app_description"
        android:icon="@mipmap/ic_launcher" android:roundIcon="@mipmap/ic_launcher" android:hasCode="true" android:allowBackup="false"
        android:appCategory="game" android:isGame="true"
        android:extractNativeLibs="true" android:usesCleartextTraffic="true">
        <activity android:name="android.app.NativeActivity" android:exported="true"
            android:theme="@android:style/Theme.Black.NoTitleBar.Fullscreen"
            android:screenOrientation="sensorLandscape" android:launchMode="singleTask"
            android:configChanges="orientation|screenSize|screenLayout|smallestScreenSize|keyboardHidden|keyboard|uiMode|density|navigation">
            <meta-data android:name="android.app.lib_name" android:value="astra_host" />
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
        <!-- Imported Quest apps run in the :guest process (dev.astravr.guest.Container).
             GuestActivity stands in for the app's main activity, which replaces it at launch. -->
        <activity android:name="dev.astravr.guest.GuestActivity" android:process=":guest" android:exported="false"
            android:taskAffinity="dev.astravr.host.guest" android:launchMode="singleTask"
            android:theme="@android:style/Theme.Black.NoTitleBar.Fullscreen" android:screenOrientation="sensorLandscape"
            android:hardwareAccelerated="true" android:resizeableActivity="false"
            android:configChanges="mcc|mnc|locale|touchscreen|keyboard|keyboardHidden|navigation|orientation|screenLayout|uiMode|screenSize|smallestScreenSize|fontScale|layoutDirection|density" />
        <!-- Settings > Restart AstraVR: ends the other processes and starts AstraVR again. -->
        <activity android:name="dev.astravr.host.Restarter" android:process=":restart" android:exported="false"
            android:excludeFromRecents="true" android:noHistory="true" android:theme="@android:style/Theme.Translucent.NoTitleBar" />
        <activity android:name="dev.astravr.guest.GuestLaunch" android:exported="true" android:excludeFromRecents="true"
            android:noHistory="true" android:theme="@android:style/Theme.Translucent.NoTitleBar" />
        <service android:name="dev.astravr.host.StreamService" android:exported="false"
            android:foregroundServiceType="connectedDevice" />
        <!-- The window helper (adb shell user) connects here; WmProvider only accepts the shell uid. -->
        <provider android:name="dev.astravr.host.WmProvider" android:authorities="dev.astravr.host.wm"
            android:exported="true" />
        <!-- AstraVR is the tablet's OpenXR runtime: the Khronos loader in an OpenXR app asks
             this broker for the active runtime, and the runtime library connects back here. -->
        <provider android:name="dev.astravr.host.XrBroker"
            android:authorities="org.khronos.openxr.runtime_broker;dev.astravr.host.xr"
            android:exported="true" />
        <!-- Shizuku hands its binder to AstraVR through this provider. -->
        <provider android:name="rikka.shizuku.ShizukuProvider" android:authorities="dev.astravr.host.shizuku"
            android:multiprocess="false" android:enabled="true" android:exported="true"
            android:permission="android.permission.INTERACT_ACROSS_USERS_FULL" />
        <meta-data android:name="moe.shizuku.client.V3_SUPPORT" android:value="true" />
    </application>
</manifest>
'''


def rust_flags():
    """Compiler flags that keep this computer's folders (so, its user's name) out of the APK:
    Rust puts the source path in every panic message."""
    cargo_home = os.environ.get('CARGO_HOME') or os.path.join(os.path.expanduser('~'), '.cargo')
    remap = [(cargo_home, 'cargo'), (ROOT, 'astravr')]
    flags = os.environ.get('RUSTFLAGS', '').split() + [f'--remap-path-prefix={path}={name}' for path, name in remap]
    # Separated by 0x1f rather than spaces, which these paths may contain.
    return '\x1f'.join(flags)


def build():
    env = dict(os.environ, ANDROID_NDK_HOME=short(NDK_DIR), CARGO_TARGET_DIR=TARGET, EGL_NO_PKG_CONFIG='1',
               CARGO_ENCODED_RUSTFLAGS=rust_flags())
    for abi in ABIS:
        print(f'cargo ndk build (release, {abi})...')
        run('cargo', 'ndk', '-t', abi, '--platform', '31', 'build', '--release',
            cwd=os.path.join(ROOT, 'host'), env=env)
        # The OpenXR runtime is loaded into OpenXR apps, so it comes in every ABI AstraVR
        # ships (an x86_64 emulator app loads the x86_64 one).
        print(f'cargo ndk build (release, OpenXR runtime, {abi})...')
        run('cargo', 'ndk', '-t', abi, '--platform', '31', 'build', '--release',
            cwd=os.path.join(ROOT, 'openxr'), env=env)
    # The guest runtime runs imported Quest apps, which are arm64 only.
    print('cargo ndk build (release, guest runtime)...')
    run('cargo', 'ndk', '-t', 'arm64-v8a', '--platform', '31', 'build', '--release',
        cwd=os.path.join(ROOT, 'runtime'), env=env)


def ensure_keystore():
    if os.path.exists(KS):
        return
    print('creating signing key', KS)
    run('keytool', '-genkeypair', '-keystore', KS, '-storepass', KS_PASS, '-keypass', KS_PASS,
        '-alias', 'astravr', '-keyalg', 'RSA', '-keysize', '2048', '-validity', '10000',
        '-dname', 'CN=AstraVR')


# Shizuku client library (Apache-2.0): lets AstraVR start the window helper without a
# computer. Fetched from Maven Central on first build and checked against these hashes.
SHIZUKU_DIR = os.path.join(ROOT, 'third_party', 'shizuku')
SHIZUKU = {
    'api': '4def9bde498ef8626614c2fc5db9af4749c86f16f6c33e3f5658d35e70bab59b',
    'provider': 'b0f18cd9812464ec171c53cac93a819fe411718a3965c311f01eb4de265381b3',
    'aidl': '33fe7191cdd69fcb66d649264f3b0c47acb2f3d6343afc05b98dbbff6f221963',
    'shared': '4659642c9339be0a26e9c65bb8648f7ad6d8f4a465f557993ccbc78802381635',
}
SHIZUKU_VERSION = '13.1.5'


def shizuku_jars(work):
    """The Shizuku AARs' classes.jar files, fetching and verifying the AARs if needed."""
    import hashlib, urllib.request
    os.makedirs(SHIZUKU_DIR, exist_ok=True)
    jars = []
    for name, sha in SHIZUKU.items():
        aar = os.path.join(SHIZUKU_DIR, f'{name}-{SHIZUKU_VERSION}.aar')
        if not os.path.exists(aar):
            url = f'https://repo1.maven.org/maven2/dev/rikka/shizuku/{name}/{SHIZUKU_VERSION}/{name}-{SHIZUKU_VERSION}.aar'
            print('fetching', url)
            data = urllib.request.urlopen(url, timeout=60).read()
            if hashlib.sha256(data).hexdigest() != sha:
                raise SystemExit(f'{url}: checksum mismatch')
            open(aar, 'wb').write(data)
        elif hashlib.sha256(open(aar, 'rb').read()).hexdigest() != sha:
            raise SystemExit(f'{aar}: checksum mismatch (delete it to fetch again)')
        jar = os.path.join(work, f'shizuku-{name}.jar')
        with zipfile.ZipFile(aar) as z:
            open(jar, 'wb').write(z.read('classes.jar'))
        jars.append(jar)
    return jars


def cargo_version():
    """host/Cargo.toml's version, and a version code from it (1.2.3 -> 10203)."""
    import re
    text = open(os.path.join(ROOT, 'host', 'Cargo.toml'), encoding='utf-8').read()
    name = re.search(r'^version\s*=\s*"([^"]+)"', text, re.M).group(1)
    major, minor, patch = (int(re.match(r'\d+', x).group()) for x in (name.split('.') + ['0', '0'])[:3])
    return major * 10000 + minor * 100 + patch, name


def package():
    version_code, version_name = cargo_version()
    os.makedirs(OUT, exist_ok=True)
    work = tempfile.mkdtemp(prefix='astravr_pkg_')
    try:
        # Assets: scene + audio
        assets = os.path.join(work, 'assets')
        shutil.copytree(os.path.join(ROOT, 'assets'), assets)
        man = os.path.join(work, 'AndroidManifest.xml')
        open(man, 'w').write(MANIFEST.format(vc=version_code, vn=version_name))
        # Resources: the launcher icon and the app's name and description.
        res = os.path.join(work, 'res.zip')
        run(os.path.join(BT, 'aapt2.exe'), 'compile', '--dir', os.path.join(ROOT, 'host', 'res'), '-o', res)
        raw = os.path.join(work, 'raw.apk')
        run(os.path.join(BT, 'aapt2.exe'), 'link', '-o', raw, '-I', JAR, '--manifest', man, res,
            '-A', assets, '-0', 'png', '-0', 'ogg', '-0', 'bin')

        # Java side (foreground service): javac against android.jar, then d8 to dex.
        classes = os.path.join(work, 'classes')
        dex_dir = os.path.join(work, 'dex')
        os.makedirs(classes)
        os.makedirs(dex_dir)
        java_src = [os.path.join(dp, f) for dp, _, fs in os.walk(os.path.join(ROOT, 'host', 'java')) for f in fs if f.endswith('.java')]
        libs = shizuku_jars(work)
        run(shutil.which('javac') or 'javac', '-source', '11', '-target', '11', '-Xlint:-options',
            '-cp', os.pathsep.join([JAR, *libs]), '-d', classes, *java_src)
        class_files = [os.path.join(dp, f) for dp, _, fs in os.walk(classes) for f in fs if f.endswith('.class')]
        run(os.path.join(BT, 'd8.bat'), '--lib', JAR, '--min-api', '31', '--output', dex_dir, *class_files, *libs)

        # Native library, stripped (the unstripped one stays in target/ for symbolication)
        strip = os.path.join(NDK_DIR, 'toolchains', 'llvm', 'prebuilt', 'windows-x86_64', 'bin', 'llvm-strip.exe')
        with zipfile.ZipFile(raw, 'a', zipfile.ZIP_DEFLATED) as z:
            z.write(os.path.join(dex_dir, 'classes.dex'), 'classes.dex')
            for abi, triple in ABIS.items():
                so = os.path.join(TARGET, triple, 'release', 'libastra_host.so')
                stripped = os.path.join(work, f'libastra_host_{abi}.so')
                run(strip, '--strip-debug', '-o', stripped, so)
                z.write(stripped, f'lib/{abi}/libastra_host.so')
                xr = os.path.join(work, f'libastravr_openxr_{abi}.so')
                run(strip, '--strip-debug', '-o', xr, os.path.join(TARGET, triple, 'release', 'libastravr_openxr.so'))
                z.write(xr, f'lib/{abi}/libastravr_openxr.so')
            runtime = os.path.join(work, 'libastravr_runtime.so')
            run(strip, '--strip-debug', '-o', runtime, os.path.join(TARGET, 'aarch64-linux-android', 'release', 'libastravr_runtime.so'))
            z.write(runtime, 'lib/arm64-v8a/libastravr_runtime.so')

        aligned = os.path.join(work, 'aligned.apk')
        run(os.path.join(BT, 'zipalign.exe'), '-f', '-P', '16', '4', raw, aligned)
        ensure_keystore()
        final = os.path.join(OUT, 'AstraVR.apk')
        run(os.path.join(BT, 'apksigner.bat'), 'sign', '--ks', KS, '--ks-pass', f'pass:{KS_PASS}',
            '--ks-key-alias', 'astravr', '--out', final, aligned)
        print(f'{final}  {os.path.getsize(final) / 1e6:.1f} MB  (version {version_name}, code {version_code})')
        print('  ABIs:', ', '.join(ABIS))
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == '__main__':
    if '--no-build' not in sys.argv:
        build()
    package()
