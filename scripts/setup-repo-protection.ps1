# scripts/setup-repo-protection.ps1
# Owner-only idempotent setup script (LRGEX Dev/Prod Guideline R12 / B1).
# Applies:
#   1. Default branch -> dev
#   2. Repository settings -> allow_auto_merge = true, delete_branch_on_merge = true
#   3. Branch protection on BOTH `dev` and `master`:
#        - enforce_admins = true (no direct pushes)
#        - required status checks: "Lint & Actionlint", "Build, Test & Installer", on master also "Robot test"
#        - required approving reviews = 1, dismiss_stale_reviews = true, require_code_owner_reviews = true
#
# Run AFTER PR #1 (ci/foundation) is merged into dev so the required checks exist.

$ErrorActionPreference = "Stop"
$Repo = "LRGEX/Restore"
$RequiredChecks = @{
    dev    = @("Lint & Actionlint", "Build, Test & Installer")
    master = @("Lint & Actionlint", "Build, Test & Installer", "Robot test")
}

Write-Host ""
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  LRGEX/Restore - Repo Protection Setup" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan
Write-Host ""

# 1. Verify active gh account has admin rights on LRGEX/Restore
$permJson = gh api "repos/$Repo" --jq '{user: .owner.login, admin: .permissions.admin}' 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Host "ERROR: Cannot query $Repo via gh CLI. Check 'gh auth status'." -ForegroundColor Red
    exit 1
}
$perm = $permJson | ConvertFrom-Json
if (-not $perm.admin) {
    Write-Host "ERROR: Active gh account does NOT have admin permission on $Repo." -ForegroundColor Red
    Write-Host "Switch to owner account first:" -ForegroundColor Yellow
    Write-Host "  gh auth switch --user LRGEX" -ForegroundColor Cyan
    Write-Host "Then re-run this script (and switch back with 'gh auth switch --user LRG4YOU' after)." -ForegroundColor Gray
    exit 1
}
Write-Host "[OK] Admin permission verified on $Repo" -ForegroundColor Green

# 2. Verify both dev and master branches exist
foreach ($b in @("dev", "master")) {
    gh api "repos/$Repo/branches/$b" --jq '.name' 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host "ERROR: Branch '$b' does not exist on $Repo yet." -ForegroundColor Red
        exit 1
    }
}
Write-Host "[OK] Both 'dev' and 'master' branches exist" -ForegroundColor Green

# 3. Set default branch = dev, allow_auto_merge = true, delete_branch_on_merge = true
Write-Host "[1/3] Updating repository settings (default_branch=dev, allow_auto_merge=true)..." -ForegroundColor Yellow
$repoBody = @{
    default_branch         = "dev"
    allow_auto_merge       = $true
    delete_branch_on_merge = $true
} | ConvertTo-Json
$repoBody | gh api --method PATCH "repos/$Repo" --input - --jq '{default_branch, allow_auto_merge, delete_branch_on_merge}' | Out-Null
if ($LASTEXITCODE -ne 0) { Write-Host "FAILED to update repo settings" -ForegroundColor Red; exit 1 }
Write-Host "  [OK] Repo settings updated" -ForegroundColor Green

# 4. Protect dev and master. The only difference is the robot test on master
$step = 2
foreach ($branch in @("dev", "master")) {
    $protectionBody = @{
        required_status_checks = @{
            strict   = $true
            contexts = $RequiredChecks[$branch]
        }
        enforce_admins = $true
        required_pull_request_reviews = @{
            dismiss_stale_reviews           = $true
            require_code_owner_reviews      = $true
            required_approving_review_count = 1
        }
        restrictions = $null
    } | ConvertTo-Json -Depth 6
    Write-Host "[$step/3] Applying branch protection to '$branch'..." -ForegroundColor Yellow
    $protectionBody | gh api --method PUT "repos/$Repo/branches/$branch/protection" --input - --jq '.url' | Out-Null
    if ($LASTEXITCODE -ne 0) { Write-Host "FAILED to protect branch '$branch'" -ForegroundColor Red; exit 1 }
    Write-Host "  [OK] '$branch' protected (enforce_admins=true, 1 review, dismiss_stale=true, checks=$($RequiredChecks[$branch] -join ', '))" -ForegroundColor Green
    $step++
}

Write-Host ""
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  DONE - Repo protection active!" -ForegroundColor Green
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "Remember to switch gh back for agent work if needed: gh auth switch --user LRG4YOU" -ForegroundColor Gray
