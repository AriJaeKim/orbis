import SwiftUI

// Sample-only view. It is not a service client, connection, or account reading.
struct FleetWatchDashboardSample: View {
    private struct Row: Identifiable {
        let id: String
        let source: String
        let window: String
        let state: String
        let used: Double?
        let reset: String
    }

    private let rows = [
        Row(id: "c-session", source: "Claude", window: "Session", state: "Recent",
            used: 38, reset: "Sample reset: 4:30 PM"),
        Row(id: "c-weekly", source: "Claude", window: "Weekly", state: "Recent",
            used: 64, reset: "Sample reset: Friday, 9 AM"),
        Row(id: "o-weekly", source: "Codex", window: "Weekly", state: "Stale",
            used: 72, reset: "Reset unknown"),
        Row(id: "g-unknown", source: "Gemini", window: "Usage", state: "Unknown",
            used: nil, reset: "Reset unknown")
    ]

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Text("Fleet Watch").font(.headline)
                Text("Usage at a glance").font(.largeTitle.bold())
                Text("Sample data only — no source is connected.").font(.subheadline)
                ForEach(rows) { row in
                    VStack(alignment: .leading, spacing: 8) {
                        Text("\(row.source) · \(row.window) · \(row.state) (sample)").font(.headline)
                        if let used = row.used {
                            Text("\(Int(used))% used · \(row.reset)")
                            ProgressView(value: used, total: 100)
                                .accessibilityLabel("\(row.source) \(row.window) sample: \(Int(used))% used")
                        } else {
                            Text("Usage unknown · \(row.reset)")
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding()
                    .background(Color(.secondarySystemBackground))
                    .cornerRadius(14)
                }
                Text("Agents may share an account allowance. Account relationships are unknown; totals are not combined.")
                    .font(.footnote).foregroundColor(.secondary)
                Text("Gemini is an example only; provider support is not established.")
                    .font(.footnote).foregroundColor(.secondary)
            }.padding()
        }
    }
}
