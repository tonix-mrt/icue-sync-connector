param(
    [Parameter(Mandatory = $true)]
    [string]$ExePath,
    [string]$IconPath = ""
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($IconPath)) {
    $IconPath = Join-Path $repoRoot "assets\app.ico"
}
$resolvedExe = (Resolve-Path $ExePath).Path
$resolvedIco = (Resolve-Path $IconPath).Path

$csCode = @"
using System;
using System.IO;
using System.Runtime.InteropServices;

public static class PeIconEmbedder {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr BeginUpdateResourceW(string pFileName, [MarshalAs(UnmanagedType.Bool)] bool bDeleteExistingResources);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    static extern bool UpdateResourceW(IntPtr hUpdate, IntPtr lpType, IntPtr lpName, ushort wLanguage, byte[] lpData, uint cbData);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    static extern bool EndUpdateResourceW(IntPtr hUpdate, [MarshalAs(UnmanagedType.Bool)] bool fDiscard);

    public static void Embed(string exePath, string icoPath) {
        byte[] ico = File.ReadAllBytes(icoPath);
        if (ico.Length < 6) throw new InvalidDataException("Invalid .ico file");
        ushort reserved = BitConverter.ToUInt16(ico, 0);
        ushort type = BitConverter.ToUInt16(ico, 2);
        ushort count = BitConverter.ToUInt16(ico, 4);
        if (reserved != 0 || type != 1 || count == 0) throw new InvalidDataException("Unsupported .ico header");

        // GRPICONDIR header (6 bytes) + GRPICONDIRENTRY (14 bytes each)
        byte[] grp = new byte[6 + count * 14];
        Buffer.BlockCopy(ico, 0, grp, 0, 6);

        IntPtr hUpdate = BeginUpdateResourceW(exePath, false);
        if (hUpdate == IntPtr.Zero) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());

        bool commit = false;
        try {
            const ushort langEnUs = 0x0409;
            IntPtr RT_ICON = new IntPtr(3);
            IntPtr RT_GROUP_ICON = new IntPtr(14);

            for (ushort i = 0; i < count; i++) {
                int srcOff = 6 + i * 16;
                int dstOff = 6 + i * 14;
                Buffer.BlockCopy(ico, srcOff, grp, dstOff, 12);
                ushort iconId = (ushort)(i + 1);
                grp[dstOff + 12] = (byte)(iconId & 0xFF);
                grp[dstOff + 13] = (byte)((iconId >> 8) & 0xFF);

                uint imgSize = BitConverter.ToUInt32(ico, srcOff + 8);
                uint imgOffset = BitConverter.ToUInt32(ico, srcOff + 12);
                byte[] imgData = new byte[imgSize];
                Buffer.BlockCopy(ico, (int)imgOffset, imgData, 0, (int)imgSize);

                if (!UpdateResourceW(hUpdate, RT_ICON, new IntPtr(iconId), langEnUs, imgData, imgSize)) {
                    throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
                }
            }

            if (!UpdateResourceW(hUpdate, RT_GROUP_ICON, new IntPtr(1), langEnUs, grp, (uint)grp.Length)) {
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            }
            commit = true;
        } finally {
            if (!EndUpdateResourceW(hUpdate, !commit)) {
                if (commit) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            }
        }
    }
}
"@

Add-Type -TypeDefinition $csCode
[PeIconEmbedder]::Embed($resolvedExe, $resolvedIco)
Write-Host "Embedded icon into $resolvedExe" -ForegroundColor DarkGray
