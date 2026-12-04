<#
.SYNOPSIS
    Distributes OpenCode API keys slot-by-slot (OPENCODE_KEY_1 across all targets, then OPENCODE_KEY_2, etc.).
.DESCRIPTION
    Reads OpenCode API keys from a local text file (one key per line; blank lines and `#` comments ignored)
    and uploads them as `OPENCODE_KEY_1`, `OPENCODE_KEY_2`, ... using `gh secret set` via standard input
    (never echoed or logged).

    Assigns slot 1 (`OPENCODE_KEY_1`) to every ecosystem organization and personal ops repo first, then
    slot 2 (`OPENCODE_KEY_2`) to every target, and so on, stopping gracefully when all keys are used
    (even when fewer than 200 keys are provided) and printing a per-target key assignment summary.
.PARAMETER KeyFile
    Path to the text file containing API keys (one per line).
    If omitted, searches `.\keys.txt` then `<Desktop>\keys.txt`.
.PARAMETER Orgs
    GitHub organizations to provision via `--org <org> --visibility all`.
.PARAMETER Repos
    Individual GitHub repositories (owner/repo) to provision via `--repo <owner/repo>`.
.PARAMETER MaxSlotsPerTarget
    Maximum `OPENCODE_KEY_N` slots per target (default: 20).
#>
[CmdletBinding()]
param (
    [string]$KeyFile = "",
    [string[]]$Orgs = @(
        "rb-pkg-sys",
        "rb-pkg-web",
        "rb-pkg-net",
        "rb-pkg-data",
        "rb-pkg-math",
        "rb-pkg-ai",
        "rb-pkg-crypto",
        "rb-pkg-media",
        "rb-pkg-cli",
        "rb-apps-org",
        "rb-lean"
    ),
    [string[]]$Repos = @(
        "authorss81/rbos-ops",
        "authorss81/rb-apps-ops",
        "authorss81/rb-packages-ops"
    ),
    [int]$MaxSlotsPerTarget = 20,
    [switch]$SkipExisting
)

Write-Host "==========================================================" -ForegroundColor Cyan
Write-Host " Redblue Ecosystem OpenCode Key Provisioner (Slot-by-Slot)" -ForegroundColor Cyan
Write-Host "==========================================================" -ForegroundColor Cyan

# 1. Verify GitHub CLI authentication
try {
    $null = gh auth status 2>&1
    if ($LASTEXITCODE -ne 0) {
        Write-Error "GitHub CLI ('gh') is not logged in. Please run 'gh auth login' first."
        exit 1
    }
} catch {
    Write-Error "GitHub CLI ('gh') is not installed or not in PATH. Please install from https://cli.github.com"
    exit 1
}

# 2. Resolve key file (explicit path, .\keys.txt, or Desktop\keys.txt)
$desktopDir = [Environment]::GetFolderPath('Desktop')
$fallbackDesktop = Join-Path $env:USERPROFILE "Desktop\keys.txt"
$resolvedKeyFile = $KeyFile

if ([string]::IsNullOrWhiteSpace($resolvedKeyFile)) {
    if (Test-Path -Path "keys.txt") {
        $resolvedKeyFile = (Resolve-Path "keys.txt").Path
    } elseif ($desktopDir -and (Test-Path -Path (Join-Path $desktopDir "keys.txt"))) {
        $resolvedKeyFile = Join-Path $desktopDir "keys.txt"
    } elseif (Test-Path -Path $fallbackDesktop) {
        $resolvedKeyFile = $fallbackDesktop
    } else {
        Write-Error "Key file not found! Save your keys (one per line) as 'keys.txt' on your Desktop (or pass -KeyFile <path>)."
        exit 1
    }
} elseif (-not (Test-Path -Path $resolvedKeyFile)) {
    Write-Error "Key file '$resolvedKeyFile' not found!"
    exit 1
}

# 3. Read keys cleanly (strip whitespace, empty lines, and # comments)
$allKeys = @(
    Get-Content -Path $resolvedKeyFile |
        ForEach-Object { $_.Trim() } |
        Where-Object { $_.Length -gt 0 -and -not $_.StartsWith("#") }
)
$totalKeys = $allKeys.Count

if ($totalKeys -eq 0) {
    Write-Error "Key file '$resolvedKeyFile' contains 0 valid keys."
    exit 1
}

# 4. Build unified ordered target list (11 ecosystem orgs + personal Wave 1 ops repo)
$targets = [System.Collections.Generic.List[hashtable]]::new()
foreach ($org in $Orgs) {
    if (-not [string]::IsNullOrWhiteSpace($org)) {
        $targets.Add(@{ Name = $org; Kind = "org"; Assigned = 0; Succeeded = 0; Failed = 0; Slots = [System.Collections.Generic.List[string]]::new() })
    }
}
foreach ($repo in $Repos) {
    if (-not [string]::IsNullOrWhiteSpace($repo)) {
        $targets.Add(@{ Name = $repo; Kind = "repo"; Assigned = 0; Succeeded = 0; Failed = 0; Slots = [System.Collections.Generic.List[string]]::new() })
    }
}

$targetCount = $targets.Count
if ($targetCount -eq 0) {
    Write-Error "No target organizations or repositories specified."
    exit 1
}

$maxCapacity = $targetCount * $MaxSlotsPerTarget
$usableKeys = [Math]::Min($totalKeys, $maxCapacity)
$leftoverKeys = $totalKeys - $usableKeys

Write-Host "[OK] Loaded $totalKeys API key(s) from '$resolvedKeyFile'." -ForegroundColor Green
Write-Host "[OK] Provisioning across $targetCount targets (slot 1 for all, then slot 2 for all, ...)." -ForegroundColor Green
if ($leftoverKeys -gt 0) {
    Write-Warning "$leftoverKeys key(s) exceed capacity ($targetCount targets x $MaxSlotsPerTarget slots = $maxCapacity) and will remain unused."
}
Write-Host "----------------------------------------------------------"

# 4b. Inspect already-populated OPENCODE_KEY_N per target when -SkipExisting is set
foreach ($t in $targets) {
    $t.ExistingSlots = [System.Collections.Generic.HashSet[string]]::new()
    if ($SkipExisting) {
        if ($t.Kind -eq "org") {
            $lines = @(gh secret list --org $($t.Name) 2>$null)
        } else {
            $lines = @(gh secret list --repo $($t.Name) 2>$null)
        }
        foreach ($ln in $lines) {
            if ($ln -match '^(OPENCODE_KEY_\d+)\b') {
                [void]$t.ExistingSlots.Add($Matches[1])
            }
        }
    }
}

# 5. Upload slot-by-slot: OPENCODE_KEY_1 for every target, then OPENCODE_KEY_2 for every target, ...
$totalSuccess = 0
$totalFailed = 0
$keyCursor = 0

for ($slot = 1; $slot -le $MaxSlotsPerTarget; $slot++) {
    if ($keyCursor -ge $usableKeys) {
        break
    }
    $secretName = "OPENCODE_KEY_$slot"
    Write-Host "`n=== Slot $slot ($secretName) across targets ===" -ForegroundColor Yellow

    foreach ($t in $targets) {
        if ($keyCursor -ge $usableKeys) {
            break
        }
        if ($SkipExisting -and $t.ExistingSlots.Contains($secretName)) {
            Write-Host "  Skipping $secretName on $($t.Name) (already set)" -ForegroundColor DarkGray
            continue
        }

        $keyValue = $allKeys[$keyCursor]
        $keyCursor++
        $t.Assigned++
        $t.Slots.Add($secretName)

        $targetLabel = "$($t.Name) [$($t.Kind)]"
        Write-Host "  Setting $secretName on $targetLabel... " -NoNewline

        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = "gh"
        if ($t.Kind -eq "org") {
            $psi.Arguments = "secret set $secretName --org $($t.Name) --visibility all"
        } else {
            $psi.Arguments = "secret set $secretName --repo $($t.Name)"
        }
        $psi.RedirectStandardInput = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true

        $proc = [System.Diagnostics.Process]::Start($psi)
        # Write raw key without appending Windows CR/LF
        $proc.StandardInput.Write($keyValue)
        $proc.StandardInput.Close()
        $stdout = $proc.StandardOutput.ReadToEnd()
        $stderr = $proc.StandardError.ReadToEnd()
        $proc.WaitForExit()

        if ($proc.ExitCode -eq 0) {
            Write-Host "[OK]" -ForegroundColor Green
            $t.Succeeded++
            $totalSuccess++
        } else {
            Write-Host "[FAILED]" -ForegroundColor Red
            Write-Warning "    $($t.Name) $secretName error: $($stderr.Trim())"
            $t.Failed++
            $totalFailed++
        }
    }
}

# 6. Per-repo / per-org summary
Write-Host "`n==========================================================" -ForegroundColor Cyan
Write-Host " Per-Repo / Per-Org Key Assignment Summary" -ForegroundColor Cyan
Write-Host "==========================================================" -ForegroundColor Cyan
foreach ($t in $targets) {
    $slotRange = if ($t.Slots.Count -gt 0) {
        if ($t.Slots.Count -eq 1) { $t.Slots[0] } else { "$($t.Slots[0])..$($t.Slots[$t.Slots.Count - 1])" }
    } else {
        "none"
    }
    $color = if ($t.Failed -gt 0) { "Yellow" } elseif ($t.Assigned -eq 0) { "DarkGray" } else { "Green" }
    Write-Host ("  {0,-24} | {1,-4} | assigned: {2,2} | ok: {3,2} | failed: {4,2} | {5}" -f $t.Name, $t.Kind, $t.Assigned, $t.Succeeded, $t.Failed, $slotRange) -ForegroundColor $color
}

Write-Host "----------------------------------------------------------"
Write-Host " Total keys loaded: $totalKeys | Assigned: $keyCursor | Succeeded: $totalSuccess | Failed: $totalFailed" -ForegroundColor Cyan
if ($totalFailed -gt 0) {
    Write-Host " Note: check 'gh auth status' (needs admin:org/repo scopes) for any failed targets." -ForegroundColor Red
}
Write-Host "==========================================================" -ForegroundColor Cyan
