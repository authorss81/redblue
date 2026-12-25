$token = Read-Host "Paste new GH_PAT"
if ([string]::IsNullOrWhiteSpace($token)) {
    Write-Error "No token entered; aborting."
    exit 1
}

$repos = @(
    "authorss81/rbops",
    "authorss81/rb-packages-ops",
    "authorss81/rb-apps-ops",
    "authorss81/rbos-ops",
    "authorss81/rb-ide-ops",
    "rbl-ide/ops",
    "rbl-os/ops",
    "rbl-gui/ops",
    "rb-lean/rean-ops",
    "rb-pkg-sys/ops",
    "rb-pkg-web/ops",
    "rb-pkg-net/ops",
    "rb-pkg-data/ops",
    "rb-pkg-math/ops",
    "rb-pkg-ai/ops",
    "rb-pkg-crypto/ops",
    "rb-pkg-media/ops",
    "rb-pkg-cli/ops",
    "rb-apps-org/ops"
)

foreach ($repo in $repos) {
    Write-Host "Updating GH_PAT on $repo..." -NoNewline
    gh secret set GH_PAT -R $repo --body $token
    if ($LASTEXITCODE -eq 0) {
        Write-Host " OK" -ForegroundColor Green
    } else {
        Write-Host " FAILED" -ForegroundColor Red
    }
}
