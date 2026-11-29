$ErrorActionPreference = 'Stop'
# Fallback only: the client resets static DNS natively and reaches this script when the
# native API is unavailable or failed. Use the local adapter snapshot instead of loading
# the NetAdapter CIM provider; a vanished adapter has nothing left to reset.
foreach ($adapter in [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
    if (-not $adapter.Supports([System.Net.NetworkInformation.NetworkInterfaceComponent]::IPv4)) { continue }
    if ($adapter.GetIPProperties().GetIPv4Properties().Index -ne __IFINDEX__) { continue }
    Set-DnsClientServerAddress -InterfaceIndex __IFINDEX__ -ResetServerAddresses
    break
}
