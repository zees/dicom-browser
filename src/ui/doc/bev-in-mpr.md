# Plan for Implementing Beams-Eye View (BEV) in MPR Viewer

**Overview:**  
The BEV feature will allow users to select a treatment beam from an RT Plan and visualize the patient anatomy as seen from the beam’s perspective. This includes rendering the BEV at the correct gantry/collimator/table angles, overlaying the MLC (multi-leaf collimator) shape, and supporting dynamic updates for rotating beams.

---

## 1. Beam Selection UI

- Extend the MPR viewer UI to include a beam selection dropdown or list.
- Use existing RT Plan parsing in rt_bundle.rs to populate the list.
- On selection, store the active beam in the MPR viewer state.

## 2. BEV Rendering with Correct Angles

- Implement a BEV camera/view matrix calculation in geometry.rs, using beam angles.
- Add a BEV rendering mode to mod.rs, switching the slice extraction to project along the beam axis.
- Use or extend slice extraction logic in slice_extraction.rs for BEV projection.

## 3. MLC Overlay

- Parse and store MLC leaf/jaw positions for the selected beam.
- Implement a function to transform MLC coordinates into BEV image space.
- Render the MLC shape as an overlay in the BEV, using existing overlay patterns in mod.rs.

## 4. Dynamic Updates for Rotating Beams

- Add UI controls for scrubbing/animating through beam control points.
- Update BEV camera and MLC overlay in real time as the beam angle changes.
- Ensure efficient re-rendering by leveraging existing update patterns in mod.rs.

## 5. Integration and Testing

- Integrate BEV mode as a toggle or additional panel in the MPR viewer.
- Test with various RT Plan datasets (static beams, IMRT, VMAT).
- Validate geometric accuracy of BEV and MLC overlays.

---

**References:**  

- src/ui/mpr_viewer/mod.rs: Main entry for MPR viewer logic and UI  
- src/ui/mpr_viewer/geometry.rs: Geometry and transformation utilities  
- src/ui/mpr_viewer/slice_extraction.rs: Slice and projection logic  
- src/model/rt_bundle.rs: RT Plan, beam, and MLC data structures  
- src/ui/rt_bundle_viewer.rs: RT Plan and beam listing UI
