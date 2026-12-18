# Starts (or restarts) the AstraVR window helper on the Android device. It runs as the adb
# shell user, which lets it create virtual displays for VR app windows, launch apps on them,
# inject input and capture app audio. It keeps running after adb disconnects, until the
# device reboots. Run it again after installing a new AstraVR build.
#
#   powershell -File tools\wm-helper.ps1 [-Serial <adb serial>]
#
# Without -Serial it uses $env:ANDROID_SERIAL, or the only device adb sees.
param([string]$Serial = $env:ANDROID_SERIAL)

$sel = if ($Serial) { @('-s', $Serial) } else { @() }
$apk = (adb @sel shell pm path dev.astravr.host) -replace '^package:', ''
if (-not $apk) { Write-Error "AstraVR is not installed (or adb sees no single device; pass -Serial)"; exit 1 }
adb @sel shell "pkill -f dev.astravr.host.wm.Helper" 2>$null | Out-Null
adb @sel shell "CLASSPATH=$($apk.Trim()) nohup app_process / dev.astravr.host.wm.Helper > /data/local/tmp/astravr-wm.log 2>&1 &"
Start-Sleep 2
$pid_ = adb @sel shell "pgrep -f dev.astravr.host.wm.Helper"
if ($pid_) { "window helper running (pid $pid_); log: /data/local/tmp/astravr-wm.log" } else { adb @sel shell cat /data/local/tmp/astravr-wm.log; exit 1 }
