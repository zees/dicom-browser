# Changelog

All notable changes to this project will be documented in this file.

## [0.9.6] - 2026-07-27

### Features

- Multiple backends / tree tabs — work with several archives at once in separate tree tabs (#115), with keyboard tab switching and Ctrl+Tab to switch viewers.
- Improved tree search & navigation — matches patient-level attributes, and searching no longer force-loads series lists of unexpanded studies (#113).
- Contour interaction — double-click an attribute to show 2D contours; double-click in the ROI Overview to show a 3D contour and center the ROI (#114).
- RT Dose in bundles — handle more than one RT Dose file in an RT Bundle (#109); dose-wash scale adapts when doses are summed.
- International character sets — resolve/display Chinese & Japanese characters correctly.
- Configurable text colors (#117) and per-source-group visibility toggling.
- DICOMweb delete support and JSON/YAML unfolding in addition to XML (#111).

### Fixes

- Tilted contours were being flattened into views; fixed coronal-view contours and Pixel Plane characteristics in ROI Overview.
- Displaying series from other locations, opening DICOM dumps from drop-in folders, and rendering objects viewed late (#107).
- Slow filesystem backend (#104); diffing the same instance from different servers.
- Tree-search reset when switching archive (#112); view-area resizing; 3D view.

### Internal

- Refactored several large files

## [0.9.5] - 2026-07-15

Many new features and fixes.

## [0.9.0] - 2026-04-07

Initial version.
