import Ajv2020 from "ajv/dist/2020.js";
import addFormats from "ajv-formats";
import generated from "../../test/fixtures/hub-wire.schema.json" with { type: "json" };

const count = { type: "integer", minimum: 0 };
const schemas = {
  ...generated,
  MachineEvent: {
    ...generated.MachineEvent,
    allOf: [
      { properties: { sequence: { minimum: 1 } } },
      { if: { required: ["kind"], properties: { kind: { enum: ["pane_added", "pane_exited", "pane_removed"] } } }, then: { properties: { pane_id: { type: "string" } } } },
      { if: { required: ["kind"], properties: { kind: { const: "daemon_disconnected" } } }, then: { required: ["diagnostic"] } },
      { if: { required: ["enrichment_pending"] }, then: { properties: { kind: { const: "daemon_error" } } } },
    ],
  },
  StreamMetadata: {
    $id: "urn:cassy:hub:StreamMetadata",
    type: "object",
    additionalProperties: false,
    required: ["kind", "epoch", "oldest_sequence", "latest_sequence", "retained"],
    properties: { kind: { const: "stream_metadata" }, epoch: { type: "string", minLength: 1 }, oldest_sequence: count, latest_sequence: count, retained: count },
  },
  ReplayComplete: {
    $id: "urn:cassy:hub:ReplayComplete",
    type: "object",
    additionalProperties: false,
    required: ["kind"],
    properties: { kind: { const: "replay_complete" } },
  },
};

export const hubWireValidator = addFormats(new Ajv2020({
  strict: false,
  schemas: Object.values(schemas),
  formats: { uint8: true, uint16: true, uint32: true, uint64: true },
}));

export function assertHubWire(schema: keyof typeof schemas, payload: unknown): void {
  const id = `urn:cassy:hub:${schema}`;
  const validate = hubWireValidator.getSchema(id);
  if (!validate) throw Object.assign(new Error(`Unknown hub wire schema: ${id}`), { schemaId: id });
  if (!validate(payload)) throw Object.assign(new Error(`${id}: ${hubWireValidator.errorsText(validate.errors)}`), { schemaId: id });
}
