function New-NativeBuildIdentity([string] $Payload, [string] $Version, [string] $SourceSha, [string] $Output) {
    if ($Version -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?\z' -or
        $SourceSha -cnotmatch '\A[0-9a-f]{40}\z') {
        throw 'Native setup requires a Cargo application version and a full source SHA.'
    }
    $hashes = [ordered]@{}
    foreach ($name in 'focuser-ui.exe', 'focuser-native.exe', 'focuser-cli.exe') {
        $hashes[$name] = (Get-FileHash -LiteralPath (Join-Path $Payload $name) -Algorithm SHA256).Hash.ToLowerInvariant()
    }
    [ordered]@{ applicationVersion = $Version; sourceSha = $SourceSha; binaries = $hashes } |
        ConvertTo-Json | Set-Content -LiteralPath $Output -Encoding Ascii
    (Get-FileHash -LiteralPath $Output -Algorithm SHA256).Hash.ToLowerInvariant()
}
