# Remove fiv from Open with and Default apps (current user). Photos then open with
# whatever Windows picks next; choose another default in Settings if asked.
$progId = 'fiv.image'
$hkcu = [Microsoft.Win32.Registry]::CurrentUser
$exts = '.jpg', '.jpeg', '.jfif', '.png', '.webp', '.bmp', '.gif', '.tif', '.tiff', '.heic', '.heif', '.avif',
        '.arw', '.raf', '.dng', '.nef', '.cr2', '.orf', '.rw2'
foreach ($e in $exts) {
    $k = $hkcu.OpenSubKey("Software\Classes\$e\OpenWithProgids", $true)
    if ($k) { $k.DeleteValue($progId, $false); $k.Close() }
}
foreach ($path in "Software\Classes\$progId", 'Software\Classes\Applications\fiv.exe', 'Software\fiv') {
    $hkcu.DeleteSubKeyTree($path, $false)
}
$k = $hkcu.OpenSubKey('Software\RegisteredApplications', $true)
if ($k) { $k.DeleteValue('fiv', $false); $k.Close() }
Add-Type -Namespace Fiv -Name Shell -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, System.IntPtr a, System.IntPtr b);'
[Fiv.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
'fiv removed from Open with and Default apps'
