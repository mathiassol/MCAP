# MCAP installer bootstrap (Windows 10/11, Windows PowerShell 5.1 or PowerShell 7+).
#
#   irm https://raw.githubusercontent.com/mathiassol/MCAP/main/scripts/install.ps1 | iex
#
# Downloads the latest MCAP-Setup.exe from GitHub Releases and runs it with --silent, so
# the result is identical to running the installer by hand: per-user install to
# %LOCALAPPDATA%\Programs\MCAP, Start Menu + Desktop shortcuts, "Installed apps" entry,
# then MCAP starts. No administrator rights are needed.
#
# Optional environment variables:
#   MCAP_NO_LAUNCH=1   do not start MCAP after installing
#   MCAP_SETUP_URL     alternative MCAP-Setup.exe URL (testing / mirrors)

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is very slow with the progress bar
    try {
        # Windows PowerShell 5.1 on older Windows 10 builds may not offer TLS 1.2 by default.
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    } catch { }

    $url = 'https://github.com/mathiassol/MCAP/releases/latest/download/MCAP-Setup.exe'
    if ($env:MCAP_SETUP_URL) { $url = $env:MCAP_SETUP_URL }

    $dir = Join-Path ([IO.Path]::GetTempPath()) ('mcap-install-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $setup = Join-Path $dir 'MCAP-Setup.exe'
    $log = Join-Path $env:LOCALAPPDATA 'MCAP\setup.log'

    try {
        Write-Host 'Downloading MCAP-Setup.exe ...'
        try {
            Invoke-WebRequest -Uri $url -OutFile $setup -UseBasicParsing
        } catch {
            $status = $null
            try { $status = [int]$_.Exception.Response.StatusCode } catch { }
            # Windows PowerShell 5.1 reports GitHub's 404 as "connection closed", so ask
            # releases/latest directly: it redirects to /releases/tag/<tag> only if a release exists.
            $noRelease = $false
            try {
                $req = [Net.HttpWebRequest]::Create('https://github.com/mathiassol/MCAP/releases/latest')
                $req.AllowAutoRedirect = $false
                $req.UserAgent = 'MCAP-install'
                $resp = $req.GetResponse()
                $noRelease = -not ("$($resp.Headers['Location'])" -match '/releases/tag/')
                $resp.Close()
            } catch { }
            if ($status -eq 404 -or $noRelease) {
                Write-Host 'No MCAP release has been published yet.' -ForegroundColor Yellow
            } else {
                Write-Host "Download failed: $($_.Exception.Message)" -ForegroundColor Red
                Write-Host 'Check your internet connection, or get MCAP-Setup.exe from https://github.com/mathiassol/MCAP/releases'
            }
            return
        }

        $setupArgs = @('--silent')
        if ($env:MCAP_NO_LAUNCH -and $env:MCAP_NO_LAUNCH -ne '0') { $setupArgs += '--no-launch' }

        Write-Host 'Installing the latest MCAP ...'
        # Not `Start-Process -Wait`: that also waits for MCAP itself, which Setup starts at the end.
        $proc = Start-Process -FilePath $setup -ArgumentList $setupArgs -PassThru
        $null = $proc.Handle      # keep a handle so ExitCode is available after exit
        $proc.WaitForExit()
        $code = $proc.ExitCode

        switch ($code) {
            0 {
                $dest = Join-Path $env:LOCALAPPDATA 'Programs\MCAP\MCAP.exe'
                Write-Host "MCAP is installed: $dest" -ForegroundColor Green
                Write-Host 'Start it from the Start menu or the desktop shortcut.'
            }
            2 { Write-Host 'No MCAP release has been published yet.' -ForegroundColor Yellow }
            3 { Write-Host 'Could not reach GitHub. Check your internet connection.' -ForegroundColor Red }
            4 { Write-Host 'The download failed verification (SHA-256 mismatch). Please try again.' -ForegroundColor Red }
            5 { Write-Host 'Another MCAP setup is already running.' -ForegroundColor Yellow }
            default { Write-Host "MCAP setup failed (exit code $code)." -ForegroundColor Red }
        }
        if ($code -ne 0 -and (Test-Path $log)) {
            Write-Host "Last lines of ${log}:"
            Get-Content -Path $log -Tail 6 | ForEach-Object { Write-Host "  $_" }
        }
    } finally {
        Remove-Item -Recurse -Force -Path $dir -ErrorAction SilentlyContinue
    }
}
