# Removes lsd and its thumbnail cache from Windows. In PowerShell:
#
#   irm https://lsd.today/uninstall.ps1 | iex
#
# `lsd --uninstall` runs this same script, built into lsd, with
# LSD_INSTALL_DIR set to the folder of the lsd that ran it.
#
# It removes lsd.exe from where install.ps1 puts it
# (%LOCALAPPDATA%\Programs\lsd, or $env:LSD_INSTALL_DIR), from cargo's bin
# folder and from anywhere else on the PATH, but only a program that really
# is this lsd: LSDeluxe also installs a command called lsd, and that one
# stays. install.ps1's own folder goes once it is empty, and so does its
# PATH entry. Your settings and your PowerShell profile are left alone; it
# says where lsd still comes up.

& {
    $ok = [char]0x2713
    $default = Join-Path $env:LOCALAPPDATA 'Programs\lsd'
    $cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
    $cargoExe = Join-Path $cargo 'bin\lsd.exe'
    $removed = @()
    Write-Host ''

    # Where the installer and cargo put it, then every folder on the PATH.
    $dirs = @($env:LSD_INSTALL_DIR, $default, (Join-Path $cargo 'bin')) + ($env:Path -split ';')
    foreach ($dir in ($dirs | Where-Object { $_ })) {
        $exe = Join-Path $dir 'lsd.exe'
        if ($removed -contains $exe -or -not (Test-Path -LiteralPath $exe -PathType Leaf)) {
            continue
        }
        # This lsd, by the first line of its help.
        $first = & $exe --help 2>$null | Select-Object -First 1
        if ($first -notmatch '^ls \+ display') {
            continue
        }
        if ($exe -eq $cargoExe -and (Get-Command -Name cargo -ErrorAction SilentlyContinue)) {
            # cargo forgets it too.
            & cargo uninstall lsd *> $null
        }
        Remove-Item -LiteralPath $exe -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $exe) {
            # The lsd running this can't be deleted until it quits, but on
            # the same drive it can be moved out of the way, into the temp
            # folder.
            $aside = Join-Path ([IO.Path]::GetTempPath()) "lsd-removed-$([guid]::NewGuid().ToString('N')).exe"
            Move-Item -LiteralPath $exe -Destination $aside -Force -ErrorAction SilentlyContinue
        }
        if (Test-Path -LiteralPath $exe) {
            Write-Host "  ! Couldn't remove $exe while it runs. Remove it yourself once lsd has quit."
            continue
        }
        # What install.ps1 set aside when it replaced a running lsd.
        Get-ChildItem -LiteralPath $dir -Filter 'lsd.exe.*.old' -ErrorAction SilentlyContinue |
            Remove-Item -Force -ErrorAction SilentlyContinue
        Write-Host "  $ok Removed $exe"
        $removed += $exe
    }
    if (-not $removed) {
        Write-Host "  $ok Nothing to remove: lsd isn't installed"
    }

    if ((Test-Path -LiteralPath $default) -and -not (Get-ChildItem -LiteralPath $default -Force)) {
        Remove-Item -LiteralPath $default -Force
        $key = 'HKCU:\Environment'
        $stored = (Get-Item -LiteralPath $key).GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $entries = @($stored -split ';' | Where-Object { $_ })
        $kept = @($entries | Where-Object {
                [Environment]::ExpandEnvironmentVariables($_).Replace('/', '\').TrimEnd('\') -ne $default
            })
        if ($kept.Count -lt $entries.Count) {
            Set-ItemProperty -LiteralPath $key -Name Path -Type ExpandString -Value ($kept -join ';')
            # Setting a variable through .NET tells Windows the environment
            # changed, so new terminals see the new PATH.
            [Environment]::SetEnvironmentVariable('LSD_INSTALL_PATH_CHANGED', '1', 'User')
            [Environment]::SetEnvironmentVariable('LSD_INSTALL_PATH_CHANGED', $null, 'User')
            Write-Host "  $ok Took $default off your PATH"
        }
    }

    # lsd keeps its cache here, apart from its settings and history.
    $base = if ($env:XDG_CACHE_HOME -and [IO.Path]::IsPathRooted($env:XDG_CACHE_HOME)) {
        $env:XDG_CACHE_HOME
    } else {
        $env:LOCALAPPDATA
    }
    $cache = Join-Path $base 'lsd\cache'
    if (Test-Path -LiteralPath $cache) {
        $files = Get-ChildItem -LiteralPath $cache -Recurse -File -Force -ErrorAction SilentlyContinue
        $size = '{0:N1} MB' -f ([double]($files | Measure-Object -Property Length -Sum).Sum / 1e6)
        Remove-Item -LiteralPath $cache -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host "  $ok Removed the thumbnail cache at $cache ($size)"
    }

    $documents = [Environment]::GetFolderPath('MyDocuments')
    $profiles = @(
        (Join-Path $documents 'PowerShell\Microsoft.PowerShell_profile.ps1'),
        (Join-Path $documents 'WindowsPowerShell\Microsoft.PowerShell_profile.ps1')
    )
    $setUp = @($profiles | Where-Object {
            (Test-Path -LiteralPath $_) -and (Select-String -LiteralPath $_ -Pattern 'lsd --init' -SimpleMatch -Quiet)
        })
    if ($setUp) {
        Write-Host ''
        Write-Host '  Your PowerShell profile still sets up lsd. Remove that line when you like:'
        $setUp | ForEach-Object { Write-Host "    $_" }
    }
    Write-Host ''
    Write-Host '  To install lsd again: irm https://lsd.today/install.ps1 | iex'
}
