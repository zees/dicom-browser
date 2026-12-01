# MetaImage manifest

A MetaImage file (`.mha`, `.mhd`) carries an image and its geometry, but no
patient, no study and no description. Research datasets usually keep that
information elsewhere, often in a table per dataset, and every dataset has its
own columns and codes.

DICOM Browser does not read those tables. It reads one format of its own, the
**manifest**: a JSON file next to the MetaImage files that says which patient
and study each file belongs to and which DICOM attributes it gets. Converting
a dataset's own metadata into a manifest is a separate step, done with a
script or by an AI working from this page and the
[JSON Schema](metaimage_manifest.schema.json).

## Where it goes

Save the manifest as **`dicom-browser-manifest.json`** in the folder with the
MetaImage files. DICOM Browser reads it:

- in *File → Open MetaImage Folder…*: the list shows a *Patient* column, and
  *Convert to DICOM…* takes patients, studies and attributes from it;
- when a listed file opens in the MPR viewer: the tab carries the manifest's
  patient, so the files of one patient group together.

After editing the manifest, press *Refresh* in the list.

## Structure

The layout follows the DICOM levels: patients hold studies, studies hold
series, and each series is one file.

```json
{
  "format": "dicom-browser/metaimage-manifest",
  "version": 1,
  "source": "Where the data came from and which rules made this manifest",
  "patients": [
    {
      "attributes": { "PatientID": "P001", "PatientName": "Example^P001", "PatientSex": "F" },
      "studies": [
        {
          "attributes": { "PatientAge": "007Y", "StudyDescription": "Head CT" },
          "series": [
            { "file": "P001_CT.mha", "modality": "CT",
              "attributes": { "SeriesDescription": "P001_CT" } }
          ]
        }
      ]
    }
  ]
}
```

| Key | Required | Meaning |
|---|---|---|
| `format` | yes | Always `"dicom-browser/metaimage-manifest"`. |
| `version` | yes | Always `1`. |
| `source` | no | Free text. Record the source files and every rule used to make the manifest (the age rule, for example). |
| `patients[]` | yes | One entry per patient. Its `attributes` must contain `PatientID`, unique in the manifest. |
| `studies[]` | yes | At least one per patient. Every file in one study shares the Study and Frame of Reference UIDs. |
| `series[]` | yes | At least one per study. |
| `series[].file` | yes | A file name in the manifest's folder (no subfolders), `.mha` or `.mhd`. Each file at most once. A file that isn't there (yet) is a warning, not an error, so one manifest can describe a whole cohort that is downloaded in parts. |
| `series[].modality` | no | `"CT"` or `"MR"`. When given, the list's *Modality* column shows it and can't be changed. |
| `series[].label_maps[]` | no | Label maps on the series' grid (see below). |

Unknown keys are errors.

## Attributes

Attribute keys are DICOM keywords. Each block accepts only the keywords of its
level:

| Level | Keyword | VR | Rules |
|---|---|---|---|
| patient | `PatientID` | LO | Required. At most 64 characters. |
| patient | `IssuerOfPatientID` | LO | |
| patient | `PatientName` | PN | `Family^Given^Middle^Prefix^Suffix`. |
| patient | `PatientSex` | CS | `M`, `F` or `O` only. |
| patient | `EthnicGroups` | UC | A **list** of strings, e.g. `["Hispanic or Latino"]`. |
| patient | `PatientComments` | LT | |
| study | `PatientAge` | AS | Exactly 3 digits and a unit: `nnnD`, `nnnW`, `nnnM` or `nnnY`. **A study attribute**: the age at that study. |
| study | `PatientSize` | DS | Metres. A number or a decimal string. |
| study | `PatientWeight` | DS | Kilograms. |
| study | `StudyDescription` | LO | Default: `MetaImage <folder>`. |
| study | `StudyID` | SH | At most 16 characters. |
| study | `AccessionNumber` | SH | |
| study | `StudyDate` | DA | `YYYYMMDD`. Default: the conversion date. |
| study | `StudyTime` | TM | `HHMMSS`. |
| series | `SeriesDescription` | LO | Default: the file name without extension. |
| series | `SeriesNumber` | IS | An integer. Default: the series' position in its study, from 1. |
| series | `BodyPartExamined` | CS | Upper case, e.g. `HEAD`. |
| series | `ProtocolName` | LO | |
| series | `ContrastBolusAgent` | LO | Leave it out when no contrast was used. |

For every value:

- Strings, except `EthnicGroups` (a list) and the DS and IS attributes, which
  also take JSON numbers.
- Never empty: **leave an unknown attribute out** instead of writing `""` or
  `null`.
- No `\` and no control characters (line breaks are allowed in
  `PatientComments`).

Everything else is the converter's: UIDs, geometry, pixel data, dates other
than the study's, and the de-identification attributes. `PatientBirthDate` is
deliberately not allowed, because converted series declare
`PatientIdentityRemoved = YES`. When a series carries a patient characteristic
(sex, age, size, weight or ethnic groups), the converter adds
*Retain Patient Characteristics Option* (DCM 113108) to the
De-identification Method Code Sequence.

### Conversion rules worth fixing in `source`

- **Age.** AS allows 3 digits. Use days up to 999 days, otherwise whole months
  (`floor(days / 30.4375)`), which keeps the precision children's ages need.
  1099 days, for example, is `036M`. Over 999 months, use years.
- **Sex.** Map the dataset's terms to `M`, `F` or `O`; leave it out when it is
  unknown.
- **Race and ethnicity** both go into `EthnicGroups`, one list entry each,
  as the dataset writes them. Don't use the retired `EthnicGroup` (0010,2160).
- **Patient ID.** Take the dataset's subject ID as it is; don't invent one.
  When the dataset has no name, `PatientName` can be an alias built from the
  dataset and the ID (`Dataset^123`), or left out.

## Label maps

```json
"label_maps": [
  { "file": "labels/P001_seg.mha",
    "segments": {
      "1": { "label": "Brain",
             "code": { "scheme": "SCT", "value": "12738006", "meaning": "Brain" } }
    } }
]
```

`file` is relative to the manifest's folder (subfolders allowed, no `..`).
Segment keys are the label values (integers from 1). `code` is optional.

The format defines label maps now so that version 1 manifests stay valid, and
they are validated. The app does not use them yet: pair a label map with
*Add label map…* on the MetaImage tab.

## Errors

The manifest is read strictly. A manifest with any error is **not used at
all**: the list shows the errors, each with where it was found, and
*Convert to DICOM…* stays off until the manifest is fixed or removed. For
example:

```text
patients[0].attributes.PatientAge: belongs in a study's attributes
patients[3].studies[0].attributes.PatientAge: "1099D": longer than 4 characters; AS is nnnD, nnnW, nnnM or nnnY
patients[7].studies[0].series[0].file: "00123_CT.txt" is not a .mha or .mhd file
```

*Copy errors* puts the list on the clipboard, to hand back to whoever (or
whatever) wrote the manifest.

Two things are only **warnings**, and the manifest is used regardless:

- a listed file that is not in the folder: the list says how many, with the
  details on hover;
- a label map file that doesn't exist.

A misspelt file name shows up twice: as a listed file that is not there, and as
a file in the folder with no patient (`—` in the *Patient* column).

Files in the folder that the manifest doesn't list are fine: they convert with
the patient typed into the form, and the conversion says so.

## Making a manifest with an AI

Give the AI:

1. this page and `metaimage_manifest.schema.json`;
2. the dataset's metadata files;
3. how the metadata's rows map to file names, or the list of MetaImage files
   (the manifest may list files that aren't downloaded yet);
4. any decisions of your own: how to name patients, what the study
   description should say, which columns to ignore.

Ask for one `dicom-browser-manifest.json`, with every rule it used recorded in
`source`. Then open the folder in DICOM Browser, which validates the result.

The manifest holds whatever the metadata held, often demographics. Keep it
with the data it describes.
