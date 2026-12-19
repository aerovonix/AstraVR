"""Builds the OpenXR test app (out/AstraVR-XrTest.apk) for arm64 and x86_64.

usage: python -I tools/xrtest/build.py [--loader DIR]

--loader DIR: also package the Khronos OpenXR loader, DIR/jni/<abi>/libopenxr_loader.so (from an
extracted openxr_loader_for_android AAR, kept outside the repo); the app then goes through it.

It declares what an app built with the Khronos loader declares: package visibility of the
runtime brokers, and the immersive HMD category.
"""
import importlib.util
import os
import shutil
import sys
import tempfile
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location('package', os.path.join(HERE, '..', 'package.py'))
pkg = importlib.util.module_from_spec(spec)
argv, sys.argv = sys.argv, ['package.py', '--with-x86_64']
LOADER = argv[argv.index('--loader') + 1] if '--loader' in argv else None
spec.loader.exec_module(pkg)
sys.argv = argv

MANIFEST = '''<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="dev.astravr.xrtest" android:versionCode="1" android:versionName="0.1">
    <uses-sdk android:minSdkVersion="29" android:targetSdkVersion="34" />
    <uses-feature android:glEsVersion="0x00030000" android:required="true" />
    <!--PERMISSIONS-->
    <!-- As the Khronos loader AAR adds: lets the app see the runtime brokers. -->
    <queries>
        <provider android:authorities="org.khronos.openxr.runtime_broker" />
        <provider android:authorities="org.khronos.openxr.system_runtime_broker" />
        <intent><action android:name="org.khronos.openxr.OpenXRRuntimeService" /></intent>
    </queries>
    <application android:label="AstraVR XR test" android:hasCode="false" android:extractNativeLibs="true">
        <activity android:name="android.app.NativeActivity" android:exported="true"
            android:configChanges="orientation|screenSize|screenLayout|keyboardHidden|keyboard|uiMode|density"
            android:screenOrientation="landscape">
            <meta-data android:name="android.app.lib_name" android:value="astravr_xrtest" />
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
                <category android:name="org.khronos.openxr.intent.category.IMMERSIVE_HMD" />
            </intent-filter>
        </activity>
    </application>
</manifest>
'''


def main():
    env = dict(os.environ, ANDROID_NDK_HOME=pkg.short(pkg.NDK_DIR), CARGO_TARGET_DIR=pkg.TARGET, CARGO_NET_OFFLINE='true')
    for abi in pkg.ABIS:
        print(f'cargo ndk build (xrtest, {abi})...')
        pkg.run('cargo', 'ndk', '-t', abi, '--platform', '29', 'build', '--release', cwd=HERE, env=env)
    work = tempfile.mkdtemp(prefix='xrtest_')
    try:
        man = os.path.join(work, 'AndroidManifest.xml')
        perms = ('<uses-permission android:name="org.khronos.openxr.permission.OPENXR" />\n'
                 '    <uses-permission android:name="org.khronos.openxr.permission.OPENXR_SYSTEM" />') if LOADER else ''
        open(man, 'w').write(MANIFEST.replace('<!--PERMISSIONS-->', perms))
        raw = os.path.join(work, 'raw.apk')
        pkg.run(os.path.join(pkg.BT, 'aapt2.exe'), 'link', '-o', raw, '-I', pkg.JAR, '--manifest', man)
        strip = os.path.join(pkg.NDK_DIR, 'toolchains', 'llvm', 'prebuilt', 'windows-x86_64', 'bin', 'llvm-strip.exe')
        with zipfile.ZipFile(raw, 'a', zipfile.ZIP_DEFLATED) as z:
            for abi, triple in pkg.ABIS.items():
                so = os.path.join(work, f'xrtest_{abi}.so')
                pkg.run(strip, '--strip-debug', '-o', so, os.path.join(pkg.TARGET, triple, 'release', 'libastravr_xrtest.so'))
                z.write(so, f'lib/{abi}/libastravr_xrtest.so')
                if LOADER:
                    z.write(os.path.join(LOADER, 'jni', abi, 'libopenxr_loader.so'), f'lib/{abi}/libopenxr_loader.so')
        aligned = os.path.join(work, 'aligned.apk')
        pkg.run(os.path.join(pkg.BT, 'zipalign.exe'), '-f', '-P', '16', '4', raw, aligned)
        pkg.ensure_keystore()
        os.makedirs(pkg.OUT, exist_ok=True)
        final = os.path.join(pkg.OUT, 'AstraVR-XrTest.apk')
        pkg.run(os.path.join(pkg.BT, 'apksigner.bat'), 'sign', '--ks', pkg.KS, '--ks-pass', f'pass:{pkg.KS_PASS}',
                '--ks-key-alias', 'astravr', '--out', final, aligned)
        print(final)
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == '__main__':
    main()
