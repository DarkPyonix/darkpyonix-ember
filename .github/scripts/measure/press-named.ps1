# Presses the element of a process's windows whose name holds -Name, through UI Automation
# (SPEC NFR-L1: opens the long conversation). Windows PowerShell, as UIAutomationClient needs.
#
# An application describes its window only once somebody asks, and that description costs it memory.
# nfr-l1.py therefore also measures the same state with -Name '' , which asks and presses nothing.
[CmdletBinding()]
param([Parameter(Mandatory = $true)][int]$ProcessId, [string]$Name = '', [int]$Seconds = 60)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$Automation = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
$All = [System.Windows.Automation.Condition]::TrueCondition
$mine = New-Object System.Windows.Automation.PropertyCondition($Automation::ProcessIdProperty, $ProcessId)
$until = (Get-Date).AddSeconds($Seconds)
$seen = @()
do {
    foreach ($window in $Automation::RootElement.FindAll($Scope::Children, $mine)) {
        $elements = @($window.FindAll($Scope::Descendants, $All))
        $seen = @()
        foreach ($element in $elements) {
            try {
                $text = $element.Current.Name
                $seen += "$($element.Current.ControlType.ProgrammaticName) '$text'"
                if (-not $Name -or $text -notlike "*$Name*") { continue }
                # The name can stand on a text inside the row that takes the press.
                $at = $element
                while ($at -and $at -ne $window) {
                    $press = $null
                    if ($at.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$press)) {
                        $press.Invoke()
                        exit 0
                    }
                    $at = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($at)
                }
            } catch [System.Windows.Automation.ElementNotAvailableException] { }
        }
        if (-not $Name -and $elements.Count -gt 0) { exit 0 }
    }
    Start-Sleep -Milliseconds 300
} while ((Get-Date) -lt $until)
Write-Output "nothing to press is named '$Name'. The window has:"
$seen | Select-Object -First 200 | Write-Output
exit 1
