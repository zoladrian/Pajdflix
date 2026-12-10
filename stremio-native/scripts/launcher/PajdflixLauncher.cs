using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Windows.Forms;

internal static class PajdflixLauncher
{
    internal static string ResolveTarget(string repository)
    {
        var roots = new[] { Path.Combine(repository, "target"), Path.Combine(repository, "target", "x86_64-pc-windows-msvc") };
        return roots.SelectMany(root => new[] { "release", "local", "debug" }.Select(profile => Path.Combine(root, profile, "stremio-native.exe")))
            .Where(IsReady)
            .OrderByDescending(path => SnapshotTime(path).HasValue)
            .ThenByDescending(path => SnapshotTime(path) ?? File.GetLastWriteTimeUtc(path))
            .ThenBy(path => path.IndexOf("release", StringComparison.OrdinalIgnoreCase) >= 0 ? 0 : 1)
            .FirstOrDefault();
    }

    private static DateTime? SnapshotTime(string path)
    {
        try
        {
            // build.rs may stamp either brand prefix; both encode the same UTC epoch ms.
            string[] prefixes = { "PajdflixSourceTime=", "SarnflixSourceTime=" };
            string comment = FileVersionInfo.GetVersionInfo(path).Comments;
            if (comment == null) return null;
            foreach (string prefix in prefixes)
            {
                long milliseconds;
                if (comment.StartsWith(prefix, StringComparison.Ordinal)
                    && Int64.TryParse(comment.Substring(prefix.Length), out milliseconds))
                    return new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc).AddMilliseconds(milliseconds);
            }
        }
        catch (Exception) { /* Older or incomplete build metadata: use file time. */ }
        return null;
    }

    private static bool IsReady(string path)
    {
        try
        {
            if (!File.Exists(Path.Combine(Path.GetDirectoryName(path), "libmpv-2.dll"))) return false;
            // Reject missing files and executables still being written by the build.
            using (var input = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read))
                return input.Length > 2 && input.ReadByte() == 'M' && input.ReadByte() == 'Z';
        }
        catch (IOException) { return false; }
        catch (UnauthorizedAccessException) { return false; }
    }

    [DllImport("iphlpapi.dll")]
    private static extern uint GetExtendedTcpTable(IntPtr table, ref int size,
        [MarshalAs(UnmanagedType.Bool)] bool sort, int addressFamily, int tableClass, uint reserved);

    private static int? FindGuiProcess()
    {
        const int ipv4 = 2;
        const int ownerPidListeners = 3;
        const uint insufficientBuffer = 122;
        const int rowSize = 24;
        const int loopback = 0x0100007f;
        const int guiPort = 35984;
        const int maintenancePort = 35985;
        int size = 0;
        if (GetExtendedTcpTable(IntPtr.Zero, ref size, false, ipv4, ownerPidListeners, 0) != insufficientBuffer)
            return null;

        // The table can grow between calls. Retry once if Windows requests a larger buffer.
        for (int attempt = 0; attempt < 2; attempt++)
        {
            IntPtr table = Marshal.AllocHGlobal(size);
            try
            {
                uint result = GetExtendedTcpTable(table, ref size, false, ipv4, ownerPidListeners, 0);
                if (result == insufficientBuffer) continue;
                if (result != 0) return null;
                int count = Marshal.ReadInt32(table);
                int? guiPid = null;
                int? maintenancePid = null;
                for (int index = 0; index < count; index++)
                {
                    IntPtr row = IntPtr.Add(table, sizeof(int) + index * rowSize);
                    if (Marshal.ReadInt32(row, 4) != loopback) continue;
                    int port = (Marshal.ReadByte(row, 8) << 8) | Marshal.ReadByte(row, 9);
                    if (port == guiPort) guiPid = Marshal.ReadInt32(row, 20);
                    if (port == maintenancePort) maintenancePid = Marshal.ReadInt32(row, 20);
                }
                // A cache helper may reserve the GUI port during an offline scan.
                return guiPid == maintenancePid ? null : guiPid;
            }
            finally { Marshal.FreeHGlobal(table); }
        }
        return null;
    }

    [STAThread]
    private static int Main(string[] args)
    {
        try
        {
            string directory = AppDomain.CurrentDomain.BaseDirectory;
            string repository = File.ReadAllText(Path.Combine(directory, "repository.txt")).Trim();
            string selected = ResolveTarget(repository);
            if (selected == null) throw new InvalidOperationException("Nie znaleziono gotowej wersji Pajdflix. Najpierw zbuduj aplikację w tym projekcie.");
            File.WriteAllText(Path.Combine(directory, "last-selection.txt"), DateTime.UtcNow.ToString("o") + Environment.NewLine + selected);
            if (args.Length == 1 && args[0] == "--resolve-only") return 0;

            int? guiPid = FindGuiProcess();
            if (guiPid.HasValue)
            {
                try
                {
                    using (var process = Process.GetProcessById(guiPid.Value))
                    {
                        string running = process.MainModule.FileName;
                        if (running.StartsWith(Path.Combine(repository, "target") + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase)
                            && (!String.Equals(running, selected, StringComparison.OrdinalIgnoreCase)
                                || process.StartTime.ToUniversalTime().AddSeconds(2) < File.GetLastWriteTimeUtc(selected)))
                        {
                            MessageBox.Show("Dostępna jest nowsza wersja Pajdflix. Zamknij działającą aplikację (również w zasobniku obok zegara) i kliknij skrót ponownie.", "Pajdflix", MessageBoxButtons.OK, MessageBoxIcon.Information);
                            return 2;
                        }
                    }
                }
                catch (ArgumentException) { /* The previous instance exited. */ }
                catch (System.ComponentModel.Win32Exception) { }
                catch (InvalidOperationException) { }
            }

            Process.Start(new ProcessStartInfo(selected) { WorkingDirectory = Path.GetDirectoryName(selected), UseShellExecute = true });
            return 0;
        }
        catch (Exception error)
        {
            MessageBox.Show(error.Message, "Pajdflix — nie można uruchomić", MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
    }
}
