# Remove fiv's RAW thumbnail provider: Explorer goes back to Windows' own provider.
$clsid = '{04EFCAAC-1F8C-4C6B-9E3F-DBA3D653A9A6}'
$tp    = '{e357fccd-a995-4576-b01f-234630154e96}'
$root  = 'HKCU\Software\Classes'
foreach ($ext in '.arw', '.raf', '.dng') {
    $v = (Get-ItemProperty "Registry::HKEY_CURRENT_USER\Software\Classes\$ext\ShellEx\$tp" -ErrorAction SilentlyContinue).'(default)'
    if ($v -eq $clsid) { reg delete "$root\$ext\ShellEx\$tp" /f | Out-Null; "unregistered $ext" }
}
reg delete "$root\CLSID\$clsid" /f 2>$null | Out-Null
Add-Type -Namespace Fiv -Name Shell -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, System.IntPtr a, System.IntPtr b);'
[Fiv.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
"done: Windows' own RAW thumbnails are back"
