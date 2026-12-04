import { gigabytes, type SystemReport } from './use-setup'

/** "This computer": its GPUs with their free memory, the RAM and the free disk, on one line. */
export function HardwareSummary({ system }: { system: SystemReport | undefined }) {
  const parts =
    system === undefined
      ? ['looking…']
      : [
          ...system.gpus.map((gpu) => `${gpu.name} · ${gigabytes(gpu.free_mb)} free`),
          `${gigabytes(system.ram_total_mb)} RAM`,
          `${gigabytes(system.disk_free_mb)} free disk`,
        ]
  return (
    <section aria-label="This computer" className="text-sm">
      <p>
        <span className="font-medium">This computer:</span> {parts.join(' · ')}
      </p>
    </section>
  )
}
