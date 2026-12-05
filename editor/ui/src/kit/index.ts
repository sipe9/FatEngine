// The editor's shared UI kit: one control per kind of data, and the rows, sections and panels
// they sit in. Every panel builds from these, so fonts, colours, sizes and editing behaviour
// (arithmetic, drag to scrub, Escape to cancel, preview/commit/cancel) are the same everywhere.
// The entry point imports kit/tokens.css and kit/kit.css once.

export { evalArithmetic } from "./arithmetic.ts";
export { AssetField, type AssetFieldProps } from "./AssetField.tsx";
export { type AssetChoice, asGuid, assetLabel, filterAssets, type Resolved, resolveAsset } from "./assets.ts";
export { ColorField, type ColorFieldProps } from "./ColorField.tsx";
export { ask, confirmDanger, type DialogButton, DialogHost, type DialogRequest } from "./dialog.tsx";
export { DirectionField, type DirectionFieldProps } from "./DirectionField.tsx";
export { diskPoint, fromAngles, fromDisk, toAngles } from "./direction.ts";
export type { EditPhase, Mixed, OnEdit, OnVectorEdit } from "./edit.ts";
export {
  Checkbox,
  type CheckboxProps,
  EnumField,
  type EnumFieldProps,
  type EnumOption,
  TextField,
  type TextFieldProps,
} from "./fields.tsx";
export { type Glyph, Icon } from "./icons.tsx";
export {
  Button,
  type ButtonProps,
  type ButtonVariant,
  IconButton,
  type IconButtonProps,
  Panel,
  type PanelProps,
  PropertyRow,
  type PropertyRowProps,
  Section,
  type SectionProps,
} from "./layout.tsx";
export { below, Menu, MenuButton, type MenuButtonProps, type MenuEntry, type MenuPlace, type MenuProps, useContextMenu } from "./menu.tsx";
export { NumberField, type NumberFieldProps } from "./NumberField.tsx";
export { clampNumber, formatNumber, type NumberFormat, stepFor } from "./numbers.ts";
export { RotationField, type RotationFieldProps } from "./RotationField.tsx";
export {
  degreesFromQuaternion,
  type EulerDegrees,
  type Quaternion,
  quaternionFromDegrees,
  sameRotation,
} from "./rotation.ts";
export { SliderField, type SliderFieldProps } from "./SliderField.tsx";
export { VectorField, type VectorFieldProps } from "./VectorField.tsx";
