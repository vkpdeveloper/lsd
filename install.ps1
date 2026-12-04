# Installs lsd on Windows. In PowerShell:
#
#   irm https://lsd.today/install.ps1 | iex
#
# lsd comes prebuilt from the latest GitHub release, for x64 and ARM64. The
# download is checked against its SHA-256 and goes to
# %LOCALAPPDATA%\Programs\lsd, or to $env:LSD_INSTALL_DIR when that is set,
# and that folder goes on your PATH. Anywhere else, build it from source with
# Rust (https://rustup.rs):
#
#   cargo install --locked --git https://github.com/vkpdeveloper/lsd lsd
#
# Leaf, the reader lsd opens documents in on macOS and Linux, has no Windows
# build, so documents open in your usual apps.
#
# Everything runs inside one script block, so nothing is left behind in your
# session, and a failure stops it with the reason.

& {
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell's progress bar makes downloads many times slower.
    $ProgressPreference = 'SilentlyContinue'
    $repo = 'https://github.com/vkpdeveloper/lsd'
    $ok = [char]0x2713

    if ($env:OS -ne 'Windows_NT') {
        throw 'install.ps1 is for Windows. On macOS and Linux: curl -fsSL https://lsd.today/install.sh | sh'
    }
    # Windows PowerShell may not offer GitHub TLS 1.2 on its own.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    # What Windows runs on, even from an x64 PowerShell on ARM.
    $arch = try {
        [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    } catch {
        $env:PROCESSOR_ARCHITECTURE
    }
    $target, $platform = switch ($arch) {
        'X64' { 'x86_64-pc-windows-msvc', 'Windows on x64' }
        'AMD64' { 'x86_64-pc-windows-msvc', 'Windows on x64' }
        'Arm64' { 'aarch64-pc-windows-msvc', 'Windows on ARM' }
    }
    if (-not $target) {
        throw "There's no prebuilt lsd for Windows on $arch. Build it from source: cargo install --locked --git $repo lsd"
    }

    $dir = if ($env:LSD_INSTALL_DIR) { $env:LSD_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\lsd' }
    # A full path with backslashes, as it goes on the PATH.
    $dir = [IO.Path]::GetFullPath($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($dir)).TrimEnd('\')
    $url = "$repo/releases/latest/download/lsd-$target.zip"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) "lsd-$([guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $zip = Join-Path $tmp 'lsd.zip'
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zip
            Invoke-WebRequest -UseBasicParsing -Uri "$url.sha256" -OutFile "$zip.sha256"
        } catch {
            throw "Couldn't download $url. Try again in a minute, or build it from source: cargo install --locked --git $repo lsd"
        }
        $size = '{0:N1} MB' -f ((Get-Item -LiteralPath $zip).Length / 1e6)
        Write-Host "  $ok Downloaded lsd for $platform  $size"
        $want = ((Get-Content -Raw -LiteralPath "$zip.sha256").Trim() -split '\s+')[0]
        if ($want -ne (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash) {
            throw "The download doesn't match its SHA-256, so nothing was installed."
        }
        Write-Host "  $ok Checked its SHA-256"
        Expand-Archive -LiteralPath $zip -DestinationPath $tmp -Force

        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $exe = Join-Path $dir 'lsd.exe'
        # A running lsd.exe can't be replaced, but it can be renamed, so the
        # old one steps aside, and comes back if the new one can't go in.
        # Old ones still running stay until next time.
        $aside = $null
        if (Test-Path -LiteralPath $exe) {
            $aside = "$exe.$([guid]::NewGuid().ToString('N')).old"
            Move-Item -LiteralPath $exe -Destination $aside
        }
        try {
            Move-Item -LiteralPath (Join-Path $tmp 'lsd.exe') -Destination $exe
        } catch {
            if ($aside) {
                Move-Item -LiteralPath $aside -Destination $exe -ErrorAction SilentlyContinue
            }
            throw
        }
        Get-ChildItem -LiteralPath $dir -Filter 'lsd.exe.*.old' |
            Remove-Item -Force -ErrorAction SilentlyContinue
        Write-Host "  $ok Installed $(& $exe --version) to $exe"
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }

    # The user's PATH as it is stored, %VARIABLES% and all, so nothing else
    # in it changes.
    $key = 'HKCU:\Environment'
    $stored = (Get-Item -LiteralPath $key).GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $entries = @($stored -split ';' | Where-Object { $_ })
    $expanded = $entries | ForEach-Object { [Environment]::ExpandEnvironmentVariables($_).Replace('/', '\').TrimEnd('\') }
    if ($expanded -notcontains $dir) {
        Set-ItemProperty -LiteralPath $key -Name Path -Type ExpandString -Value (($entries + $dir) -join ';')
        # Setting a variable through .NET tells Windows the environment
        # changed, so new terminals see the new PATH.
        [Environment]::SetEnvironmentVariable('LSD_INSTALL_PATH_CHANGED', '1', 'User')
        [Environment]::SetEnvironmentVariable('LSD_INSTALL_PATH_CHANGED', $null, 'User')
        Write-Host "  $ok Put $dir on your PATH, for terminals opened from now on"
    }
    if (($env:Path -split ';') -notcontains $dir) {
        $env:Path = "$env:Path;$dir"
    }
    $found = Get-Command -Name lsd -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($found -and $found.Path -ne (Join-Path $dir 'lsd.exe')) {
        Write-Host ''
        Write-Host "  ! Another lsd at $($found.Path) comes first on your PATH, so typing lsd runs that one."
    }

    Write-Host ''
    Write-Host '  Done. Run lsd to browse a folder, or lsd -p to print it.'
    Write-Host ''
    Write-Host '  To land in the folder you browsed to when you quit, add this line to your'
    Write-Host "  PowerShell profile ($PROFILE):"
    Write-Host ''
    Write-Host '    Invoke-Expression (& lsd --init powershell | Out-String)'
}
