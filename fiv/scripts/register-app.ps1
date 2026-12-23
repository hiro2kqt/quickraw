# Register fiv as an image viewer for the current user (no admin rights):
#   * "Open with" lists fiv for photos;
#   * Settings > Apps > Default apps lists fiv, so you can make it the default.
# Windows does not let programs set themselves as default: you confirm that once in Settings.
# Undo with unregister-app.ps1.
param([string]$Exe = (Join-Path $PSScriptRoot 'fiv.exe'))
$ErrorActionPreference = 'Stop'
if (-not (Test-Path $Exe)) { throw "fiv.exe not found: $Exe" }
$Exe = (Resolve-Path $Exe).Path

$exts = '.jpg', '.jpeg', '.jfif', '.png', '.webp', '.bmp', '.gif', '.tif', '.tiff', '.heic', '.heif', '.avif',
        '.arw', '.raf', '.dng', '.nef', '.cr2', '.orf', '.rw2'
$progId = 'fiv.image'
$open = "`"$Exe`" `"%1`""
$hkcu = [Microsoft.Win32.Registry]::CurrentUser

function Set-Key([string]$path, [hashtable]$values) {
    # CreateSubKey opens an existing key without touching its other values
    $k = $hkcu.CreateSubKey($path)
    foreach ($name in $values.Keys) { $k.SetValue($name, $values[$name]) }
    $k.Close()
}

# the file type fiv opens
Set-Key "Software\Classes\$progId" @{ '' = 'Photo (fiv)' }
Set-Key "Software\Classes\$progId\DefaultIcon" @{ '' = "`"$Exe`",0" }
Set-Key "Software\Classes\$progId\shell\open\command" @{ '' = $open }

# the application itself (Open with)
Set-Key 'Software\Classes\Applications\fiv.exe' @{ 'FriendlyAppName' = 'fiv' }
Set-Key 'Software\Classes\Applications\fiv.exe\shell\open\command' @{ '' = $open }
$st = $hkcu.CreateSubKey('Software\Classes\Applications\fiv.exe\SupportedTypes')
foreach ($e in $exts) { $st.SetValue($e, '') }
$st.Close()

# each extension: add fiv to its Open with list (leaves the current default alone)
foreach ($e in $exts) {
    $k = $hkcu.CreateSubKey("Software\Classes\$e\OpenWithProgids")
    $k.SetValue($progId, [byte[]]@(), [Microsoft.Win32.RegistryValueKind]::None)
    $k.Close()
}

# Default apps page in Settings
Set-Key 'Software\fiv\Capabilities' @{ 'ApplicationName' = 'fiv'; 'ApplicationDescription' = 'Fast image viewer for JPEG and RAW photos' }
$fa = $hkcu.CreateSubKey('Software\fiv\Capabilities\FileAssociations')
foreach ($e in $exts) { $fa.SetValue($e, $progId) }
$fa.Close()
Set-Key 'Software\RegisteredApplications' @{ 'fiv' = 'Software\fiv\Capabilities' }

Add-Type -Namespace Fiv -Name Shell -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, System.IntPtr a, System.IntPtr b);'
[Fiv.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)   # SHCNE_ASSOCCHANGED

"registered fiv ($Exe) for $($exts.Count) file types"
"Next: Settings > Apps > Default apps > fiv > set it for the types you want (opening that page now)."
Start-Process 'ms-settings:defaultapps?registeredAppUser=fiv'
