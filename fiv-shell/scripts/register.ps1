# Register fiv's RAW thumbnail provider for the current user only (no admin rights).
# Explorer then uses it for .arw .raf .dng. Undo with unregister.ps1.
param([string]$Dll = (Join-Path $PSScriptRoot 'bin\fiv_shell.dll'))
$ErrorActionPreference = 'Stop'
if (-not (Test-Path $Dll)) { throw "DLL not found: $Dll" }
$clsid = '{04EFCAAC-1F8C-4C6B-9E3F-DBA3D653A9A6}'
$tp    = '{e357fccd-a995-4576-b01f-234630154e96}'   # IThumbnailProvider handler slot
$root  = 'HKCU\Software\Classes'
reg add "$root\CLSID\$clsid" /ve /d 'fiv RAW Thumbnail Provider' /f | Out-Null
reg add "$root\CLSID\$clsid\InprocServer32" /ve /d $Dll /f | Out-Null
reg add "$root\CLSID\$clsid\InprocServer32" /v ThreadingModel /d Apartment /f | Out-Null
foreach ($ext in '.arw', '.raf', '.dng') {
    reg add "$root\$ext\ShellEx\$tp" /ve /d $clsid /f | Out-Null
    "registered $ext"
}
Add-Type -Namespace Fiv -Name Shell -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, System.IntPtr a, System.IntPtr b);'
[Fiv.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)   # SHCNE_ASSOCCHANGED
"done: Explorer will use fiv for new RAW thumbnails ($Dll)"
